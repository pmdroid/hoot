//! Fixed-host provider adapters. Callers authorize every investigation read.
//! The shared HTTP client disables redirects. Credentials are per request.
//!
//! Up to eight simultaneous requests, 12 seconds per call. Chat has a 64 KiB
//! request ceiling and 1,800 generated tokens per round. OpenRouter routes must
//! respect the account's guardrails, deny data collection and cost at most
//! $20/M input and $80/M output tokens with no fixed request charge. Set
//! a dedicated key spend limit as the hard cap across calls and retries.
mod agents;
pub mod apps;
pub(crate) mod datadog;
pub(crate) mod github;
pub(crate) mod linear;
pub(crate) mod openrouter;
mod rest;
pub(crate) mod retry;
pub(crate) mod sentry;
pub use sentry::sentry_url;

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use reqwest::{RequestBuilder, Response};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::{
    Evidence, Model, Providers, Source,
    diag::{Class, Fault},
};

#[derive(Clone)]
pub struct Client {
    #[cfg(test)]
    linear_endpoint: Option<String>,
    #[cfg(test)]
    github_endpoint: Option<String>,
    #[cfg(test)]
    datadog_endpoint: Option<String>,
    #[cfg(test)]
    sentry_endpoint: Option<String>,
    #[cfg(test)]
    agents_endpoint: Option<String>,
    http: reqwest::Client,
    slots: std::sync::Arc<Semaphore>,
}

pub fn new(http: reqwest::Client) -> Client {
    Client {
        #[cfg(test)]
        linear_endpoint: None,
        #[cfg(test)]
        github_endpoint: None,
        #[cfg(test)]
        datadog_endpoint: None,
        #[cfg(test)]
        sentry_endpoint: None,
        #[cfg(test)]
        agents_endpoint: None,
        http,
        slots: Semaphore::new(8).into(),
    }
}

#[async_trait::async_trait]
impl Providers for Client {
    async fn query(
        &self,
        key: &str,
        w: &crate::Workspace,
        action: &crate::tools::Action,
        commit: Option<&Value>,
    ) -> Result<apps::Summary> {
        ensure!(action.valid(), "invalid request");
        let _slot = self.slots.try_acquire()?;
        match action.provider() {
            "github" => github::query(self, key, &w.github_owner, action).await,
            "linear" => linear::query(self, key, &w.linear_scope, action, commit).await,
            "datadog" => datadog::query(self, key, &w.datadog_site, action).await,
            _ => sentry::query(self, key, w, action).await,
        }
    }
    async fn models(&self, key: &str) -> Result<Vec<Model>> {
        self.catalog(key).await
    }

    async fn test_model(&self, key: &str, model: &Model) -> Result<()> {
        self.probe(key, model).await
    }

    async fn sentry_choices(
        &self,
        key: &str,
        org: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<String>> {
        self.discover_sentry(key, org, project).await
    }

    async fn verify_sentry(&self, key: &str, source: &Source) -> Result<String> {
        self.verify_project(key, source).await
    }

    async fn issues(&self, key: &str, source: &Source, minutes: u32) -> Result<Evidence> {
        self.read_issues(key, source, minutes).await
    }

    async fn github_installation(&self, jwt: &str, login: &str) -> Result<u64> {
        let _slot = self.slots.try_acquire()?;
        github::installation::find(self, jwt, login).await
    }
    async fn github_token(&self, form: &[(&str, &str)]) -> Result<Value> {
        let _slot = self.slots.try_acquire()?;
        apps::logged(
            "github",
            "oauth",
            self.http
                .post(&crate::settings::credentials::oauth("github")?.token_url)
                .header("Accept", "application/json")
                .form(form),
            |data| {
                ensure!(data["access_token"].is_string(), "GitHub grant failed");
                Ok(data)
            },
        )
        .await
    }
    async fn linear_token(&self, form: &[(&str, &str)]) -> Result<Value> {
        let _slot = self.slots.try_acquire()?;
        apps::logged(
            "linear",
            "oauth",
            self.http
                .post(&crate::settings::credentials::oauth("linear")?.token_url)
                .form(form),
            |data| {
                anyhow::ensure!(data["access_token"].is_string(), "invalid token response");
                Ok(data)
            },
        )
        .await
    }
    async fn verify_datadog(&self, key: &str, site: &str) -> Result<()> {
        let _slot = self.slots.try_acquire()?;
        datadog::verify(self, key, site).await
    }
    async fn read_external(
        &self,
        key: &str,
        target: &apps::Target,
        id: Option<&str>,
    ) -> Result<apps::Summary> {
        let _slot = self.slots.try_acquire()?;
        match target {
            apps::Target::Github(owner) => github::verify(self, key, owner).await,
            apps::Target::Linear(project) => linear::read(self, key, project, id).await,
            apps::Target::Datadog(value) => datadog::read(self, key, value).await,
        }
    }
    async fn chat(&self, key: &str, request: &Value) -> Result<Value> {
        self.completion(key, request).await
    }
    async fn agent_start(
        &self,
        spec: &'static crate::agents::Spec,
        key: &str,
        idempotency: &str,
        body: &Value,
    ) -> Result<Value, crate::agents::LaunchError> {
        agents::start(self, spec, key, idempotency, body).await
    }
    async fn agent_status(
        &self,
        spec: &'static crate::agents::Spec,
        key: &str,
        ids: &crate::agents::RemoteIds,
    ) -> Result<Vec<Value>> {
        agents::status(self, spec, key, ids).await
    }
}

impl Client {
    // Rig owns generation retries so each attempt rechecks access and budget.
    // Never surface reqwest errors, which may include URLs, headers or vendor text.
    async fn request(
        &self,
        operation: &'static str,
        request: RequestBuilder,
        key: &str,
        max_bytes: usize,
    ) -> Result<Value> {
        ensure!(
            !key.trim().is_empty(),
            Fault::new(Class::Credential, "missing provider credential")
        );
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| retry::temporary().context(Fault::new(Class::Busy, "provider busy")))?;
        let start = Instant::now();
        let req = request.bearer_auth(key);
        let chat = operation == "openrouter.chat";
        let result = if chat {
            receive(req.send(), max_bytes, retry::deadline()).await
        } else {
            retry::read(operation, req, max_bytes).await
        };
        let (provider, name) = crate::diag::split(operation);
        crate::diag::provider(provider, name, start, &result, !chat, true);
        result
    }
}

// Bound the entire response, including a slow or chunked body after headers.
async fn receive(
    pending: impl Future<Output = reqwest::Result<Response>>,
    limit: usize,
    deadline: Duration,
) -> Result<Value> {
    Ok(receive_page(pending, limit, deadline).await?.0)
}

async fn receive_page(
    pending: impl Future<Output = reqwest::Result<Response>>,
    limit: usize,
    deadline: Duration,
) -> Result<(Value, Option<reqwest::header::HeaderValue>)> {
    tokio::time::timeout(deadline, async {
        let response = pending.await.map_err(|e| {
            if e.is_timeout() {
                retry::temporary().context(Fault::new(Class::Timeout, "provider timeout"))
            } else if e.is_connect() || e.is_request() {
                retry::temporary().context(Fault::new(Class::Connect, "provider unreachable"))
            } else {
                Fault::new(Class::Connect, "provider request failed").into()
            }
        })?;
        let link = response.headers().get(reqwest::header::LINK).cloned();
        Ok((read_json(response, limit).await?, link))
    })
    .await
    .map_err(|_| retry::temporary().context(Fault::new(Class::Timeout, "provider timeout")))?
}

async fn read_json(mut response: Response, limit: usize) -> Result<Value> {
    let status = response.status();
    let code = status.as_u16();
    let delay = retry::after(&response);
    if retry::status(code.into()) {
        let class = if code == 429 {
            Class::RateLimited
        } else {
            Class::Unavailable
        };
        return Err(anyhow::Error::from(retry::Temporary(delay))
            .context(Fault::new(class, "temporary provider failure").status(code)));
    }
    // Linear also reports rate limits as a GraphQL error with HTTP 400.
    let linear_400 = code == 400 && response.url().host_str() == Some("api.linear.app");
    if !status.is_success() && !linear_400 {
        let class = if matches!(code, 401 | 403) {
            Class::Unauthorized
        } else {
            Class::Rejected
        };
        return Err(Fault::new(class, "provider rejected request")
            .status(code)
            .into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        retry::temporary()
            .context(Fault::new(Class::Truncated, "provider body interrupted").status(code))
    })? {
        if chunk.len() > limit - body.len() {
            return Err(Fault::new(Class::TooLarge, "provider body too large")
                .status(code)
                .into());
        }
        body.extend_from_slice(&chunk);
    }
    let data = serde_json::from_slice(&body).map_err(|e| {
        if e.is_eof() {
            retry::temporary()
                .context(Fault::new(Class::Truncated, "provider body truncated").status(code))
        } else {
            Fault::new(Class::InvalidResponse, "invalid provider response")
                .status(code)
                .into()
        }
    })?;
    if retry::graphql_error(&data) && response.url().host_str() == Some("api.linear.app") {
        return Err(anyhow::Error::from(retry::Temporary(delay)).context(
            Fault::new(retry::graphql_class(&data), "temporary provider failure").status(code),
        ));
    }
    if linear_400 {
        return Err(
            Fault::new(Class::GraphqlErrors, "provider rejected request")
                .status(code)
                .into(),
        );
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http;

    #[tokio::test]
    async fn timeout_after_headers_is_unavailable_not_empty() {
        let stream = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
        let stalled = http::Response::new(reqwest::Body::wrap_stream(stream));
        let error = receive(async { Ok(stalled.into()) }, 100, Duration::from_millis(1))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "provider timeout");
    }

    #[tokio::test]
    async fn vendor_errors_and_oversized_bodies_are_not_echoed() {
        for status in [200, 302, 403, 429, 500] {
            let response = http::Response::builder()
                .status(status)
                .body("secret vendor text")
                .unwrap();
            let error = read_json(response.into(), 10).await.unwrap_err();
            assert!(!error.to_string().contains("secret"));
        }
    }
}
