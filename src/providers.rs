//! Fixed-host provider adapters. Callers authorize every investigation read.
//! The shared HTTP client disables redirects. Credentials are per request.
//!
//! Up to eight simultaneous requests, 12 seconds per call by default. Chat has a configurable
//! request ceiling and 1,800 generated tokens per round. OpenRouter routes must
//! respect the account's guardrails, deny data collection and cost at most
//! $20/M input and $80/M output tokens with no fixed request charge. Set
//! a dedicated key spend limit as the hard cap across calls and retries.
pub mod apps;
pub(crate) mod connection;
pub(crate) mod openrouter;
pub(crate) mod rest;
pub(crate) mod retry;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use reqwest::{RequestBuilder, Response};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::{
    Model, Providers,
    diag::{Class, Fault},
};

#[derive(Clone)]
pub struct Client {
    pub(crate) limits: crate::limits::Policy,
    context: std::sync::Arc<std::sync::Mutex<Option<openrouter::Window>>>,
    #[cfg(test)]
    graphql_endpoint: Option<String>,
    #[cfg(test)]
    plugin_endpoint: Option<String>,
    http: reqwest::Client,
    slots: std::sync::Arc<Semaphore>,
}

pub fn new(http: reqwest::Client) -> Client {
    Client {
        limits: Default::default(),
        context: Default::default(),
        #[cfg(test)]
        graphql_endpoint: None,
        #[cfg(test)]
        plugin_endpoint: None,
        http,
        slots: Semaphore::new(32).into(),
    }
}

#[async_trait::async_trait]
impl Providers for Client {
    async fn query(
        &self,
        _key: &str,
        _w: &crate::Workspace,
        action: &crate::tools::Action,
        _commit: Option<&Value>,
    ) -> Result<apps::Summary> {
        ensure!(action.valid(), "invalid request");
        let _slot = self.slots.try_acquire()?;
        anyhow::bail!("unsupported provider")
    }
    async fn model_limits(&self, key: &str, model: &str) -> Result<(Option<usize>, Option<u64>)> {
        let model = self.window(key, model).await?;
        Ok((model.context, model.output))
    }
    async fn model_budget(&self, key: &str, model: &str) -> Result<crate::ModelBudget> {
        self.window(key, model).await
    }
    async fn vision_allowed(&self, key: &str, model: &str, prices: [u64; 2]) -> bool {
        self.vision_route(key, model, prices).await.unwrap_or(false)
    }
    async fn models(&self, key: &str) -> Result<Vec<Model>> {
        self.catalog(key).await
    }

    async fn test_smart(&self, key: &str, model: &Model) -> Result<()> {
        self.probe_smart(key, model).await
    }

    async fn test_model(&self, key: &str, model: &Model) -> Result<()> {
        self.probe(key, model).await
    }

    async fn discover_binding(&self, plugin: &str, jwt: &str, resource: &str) -> Result<u64> {
        let _slot = self.slots.try_acquire()?;
        self.broker().discover(plugin, jwt, resource).await
    }
    async fn oauth_token(&self, plugin: &str, form: &[(&str, &str)]) -> Result<Value> {
        let _slot = self.slots.try_acquire()?;
        let url = &crate::settings::credentials::oauth(plugin)?.token_url;
        self.broker().token(url, form, None).await
    }
    async fn read_external(
        &self,
        key: &str,
        target: &apps::Target,
        id: Option<&str>,
    ) -> Result<apps::Summary> {
        let _slot = self.slots.try_acquire()?;
        match target {
            apps::Target::Shared(scope) => connection::read(self, key, scope, id).await,
        }
    }
    async fn chat(&self, key: &str, request: &Value) -> Result<Value> {
        self.completion(key, request).await
    }
    async fn embed(&self, key: &str, body: &Value) -> Result<Value> {
        self.request(
            "openrouter.embeddings",
            self.http
                .post("https://openrouter.ai/api/v1/embeddings")
                .json(body),
            key,
            1024 * 1024,
        )
        .await
    }
    async fn image_models(&self, key: &str) -> Result<Vec<crate::ImageModel>> {
        self.image_catalog(key).await
    }
    async fn image_route(
        &self,
        key: &str,
        model: &str,
        prompt_bytes: usize,
    ) -> Result<crate::ImageRoute> {
        self.image_endpoints(key, model, prompt_bytes).await
    }
    async fn image(
        &self,
        key: &str,
        request: &crate::ImageRequest<'_>,
    ) -> Result<crate::ImageMade> {
        self.image_request(key, request).await
    }
}

impl Client {
    fn broker(&self) -> crate::broker::Broker {
        // Reaches only the fixed provider hosts of the bundled catalog.
        let broker =
            crate::broker::Broker::stateless(crate::egress::Client::first_party(self.http.clone()));
        #[cfg(test)]
        if let Some(base) = &self.plugin_endpoint {
            return broker.with_rewrite(base);
        }
        broker
    }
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
        let mut req = request.bearer_auth(key);
        if operation.starts_with("openrouter.") {
            req = req
                .header("HTTP-Referer", "https://github.com/pmdroid/hoot")
                .header("X-OpenRouter-Title", "Hoot")
                .header("X-OpenRouter-App-Visibility", "hidden");
        }
        // A chat round and an image request are sent once. Rig retries chat,
        // and a paid image request is never repeated.
        let direct = matches!(
            operation,
            "openrouter.chat" | "openrouter.embeddings" | openrouter::images::OPERATION
        );
        let result = if operation == "openrouter.embeddings" {
            let timeout = std::time::Duration::from_secs(2);
            receive(req.timeout(timeout).send(), max_bytes, timeout).await
        } else if operation == "openrouter.chat" {
            let timeout = openrouter::chat_attempt_timeout(self.limits.chat_timeout);
            receive(req.timeout(timeout).send(), max_bytes, timeout).await
        } else if direct {
            let timeout = openrouter::images::attempt_timeout();
            receive(req.timeout(timeout).send(), max_bytes, timeout).await
        } else {
            retry::read(operation, req, max_bytes).await
        };
        let (provider, name) = crate::diag::split(operation);
        crate::diag::provider(provider, name, start, &result, !direct, true);
        result
    }
}

// Bound the entire response, including a slow or chunked body after headers.
async fn receive(
    pending: impl Future<Output = reqwest::Result<Response>>,
    limit: usize,
    deadline: Duration,
) -> Result<Value> {
    Ok(receive_page(pending, limit, deadline, false).await?.0)
}

pub(crate) async fn receive_page(
    pending: impl Future<Output = reqwest::Result<Response>>,
    limit: usize,
    deadline: Duration,
    graphql: bool,
) -> Result<(Value, Option<reqwest::header::HeaderValue>)> {
    tokio::time::timeout(deadline, async {
        let response = pending.await.map_err(|e| {
            if crate::egress::refused(&e) {
                // Stopped before sending, so there is nothing to retry.
                crate::egress::Refused.into()
            } else if e.is_timeout() {
                retry::temporary().context(Fault::new(Class::Timeout, "provider timeout"))
            } else if e.is_connect() || e.is_request() {
                retry::temporary().context(Fault::new(Class::Connect, "provider unreachable"))
            } else {
                Fault::new(Class::Connect, "provider request failed").into()
            }
        })?;
        let link = response.headers().get(reqwest::header::LINK).cloned();
        Ok((read_json(response, limit, graphql).await?, link))
    })
    .await
    .map_err(|_| retry::temporary().context(Fault::new(Class::Timeout, "provider timeout")))?
}

async fn read_json(mut response: Response, limit: usize, graphql: bool) -> Result<Value> {
    let status = response.status();
    let code = status.as_u16();
    let delay = retry::after(&response);
    if retry::status(code.into()) {
        if code == 429
            && let Some(upstream) = refused_by(&mut response).await
        {
            tracing::warn!(
                event = "provider.rate_limited",
                upstream,
                "upstream rate limit"
            );
        }
        let class = if code == 429 {
            Class::RateLimited
        } else {
            Class::Unavailable
        };
        return Err(anyhow::Error::from(retry::Temporary(delay))
            .context(Fault::new(class, "temporary provider failure").status(code)));
    }
    // Some GraphQL endpoints report rate limits as a GraphQL error with HTTP 400.
    let graphql_400 = code == 400 && graphql;
    if !status.is_success() && !graphql_400 {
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
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        if e.is_timeout() {
            return retry::temporary().context(Fault::new(Class::Timeout, "provider timeout"));
        }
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
    if retry::graphql_error(&data) && graphql {
        return Err(anyhow::Error::from(retry::Temporary(delay)).context(
            Fault::new(retry::graphql_class(&data), "temporary provider failure").status(code),
        ));
    }
    if graphql_400 {
        return Err(Fault::new(Class::Rejected, "provider rejected request")
            .status(code)
            .into());
    }
    Ok(data)
}

async fn refused_by(response: &mut Response) -> Option<String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > 16 * 1024 - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    upstream_name(&serde_json::from_slice(&body).ok()?)
}

fn upstream_name(body: &Value) -> Option<String> {
    let name = body["error"]["metadata"]["provider_name"].as_str()?;
    let plain = |c: char| c.is_ascii_alphanumeric() || " .-_".contains(c);
    ((1..=40).contains(&name.len()) && name.chars().all(plain)).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http;

    #[test]
    fn only_a_plain_upstream_name_is_logged() {
        let body = |name: &str| serde_json::json!({"error":{"metadata":{"provider_name":name}}});
        assert_eq!(upstream_name(&body("Io Net")).as_deref(), Some("Io Net"));
        assert_eq!(upstream_name(&body("see https://x.test/?k=1")), None);
        assert_eq!(upstream_name(&serde_json::json!({})), None);
    }

    #[tokio::test]
    async fn openrouter_requests_name_hoot() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(|headers: http::HeaderMap| async move {
                let get = |name| {
                    headers
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                };
                serde_json::json!({
                    "title": get("x-openrouter-title"),
                    "referer": get("http-referer"),
                    "visibility": get("x-openrouter-app-visibility"),
                })
                .to_string()
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::builder().no_proxy().build()?;
        let client = new(http.clone());
        let sent = client
            .request("openrouter.chat", http.post(&url), "fixture", 1000)
            .await?;
        let other = client
            .request("linear.read", http.post(&url), "fixture", 1000)
            .await?;
        server.abort();
        assert_eq!(sent["title"], "Hoot");
        assert_eq!(sent["referer"], "https://github.com/pmdroid/hoot");
        assert_eq!(sent["visibility"], "hidden");
        assert_eq!(other["title"], "");
        Ok(())
    }

    #[tokio::test]
    async fn chat_deadline_uses_the_configured_timeout() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(|| async {
                tokio::time::sleep(Duration::from_secs(15)).await;
                "{}"
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(25))
            .build()?;
        let mut default = new(http.clone());
        default.limits.chat_timeout = Duration::from_secs(12);
        let mut extended = default.clone();
        extended.limits.chat_timeout = Duration::from_secs(45);
        let attempt = async |client: &Client, operation| {
            let start = Instant::now();
            let result = client
                .request(operation, http.post(&url), "fixture", 100)
                .await;
            (start.elapsed().as_secs(), result)
        };
        let (chat, longer) = tokio::join!(
            attempt(&default, "openrouter.chat"),
            attempt(&extended, "openrouter.chat"),
        );
        server.abort();
        assert_eq!(chat.0, 12);
        assert_eq!(
            crate::diag::classify(&chat.1.unwrap_err()).0,
            Class::Timeout
        );
        assert_eq!(longer.1?, serde_json::json!({}));
        Ok(())
    }

    #[tokio::test]
    async fn timeout_after_headers_is_unavailable_not_empty() {
        let stream = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
        let stalled = http::Response::new(reqwest::Body::wrap_stream(stream));
        let error = receive(async { Ok(stalled.into()) }, 100, Duration::from_millis(1))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "provider timeout");
        use crate::agent::{Failure, Gap};
        assert_eq!(
            Failure::model_error(error),
            Failure::Stopped(Gap::ProviderTimeout)
        );
    }

    #[tokio::test]
    async fn vendor_errors_and_oversized_bodies_are_not_echoed() {
        for status in [200, 302, 403, 429, 500] {
            let response = http::Response::builder()
                .status(status)
                .body("secret vendor text")
                .unwrap();
            let error = read_json(response.into(), 10, false).await.unwrap_err();
            assert!(!error.to_string().contains("secret"));
        }
    }
}
