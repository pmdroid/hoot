//! Admin-only HTTP client for fixed MCP review methods.
//! This client does not use or modify the model-facing MCP dispatcher.
use super::catalog_review::{self, Pages, Tool};
use super::catalog_runtime::ReadCall;
use super::hosted::LegacyCatalog;
use super::skill_review::{ApprovedTransport, MAX_RESPONSE, Request};
use crate::broker::{Access, Broker, Registry, credential, manifest};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::Value;
use std::time::Duration;
use url::Url;
use zeroize::Zeroizing;

struct Target {
    operation: String,
    url: Url,
    limit: usize,
    timeout: Duration,
    prefix: Option<String>,
    regional: bool,
}

fn target(registry: &Registry, plugin: &str, saved: Option<&Value>) -> Result<Target> {
    let declaration = registry.get(plugin)?;
    ensure!(
        declaration.connection.is_none()
            && declaration.route_fields.is_empty()
            && matches!(declaration.credential, manifest::Credential::ApiKey { .. }),
        "requires a saved API-key MCP connection with a fixed route"
    );
    let mut choice: Option<Target> = None;
    for (operation, op) in &declaration.operations {
        if op.access != Access::Read
            || op.mcp.is_none()
            || op.method != "POST"
            || !op.body
            || op.argument_path
            || !op.query.is_empty()
            || !manifest::placeholders(&op.route)?.is_empty()
        {
            continue;
        }
        let regional = !op.regions.is_empty();
        let origin = if regional {
            let Some(saved) = saved else { continue };
            let site = saved["site"]
                .as_str()
                .context("missing reviewed MCP site")?;
            &op.regions.get(site).context("unapproved MCP site")?.origin
        } else {
            &op.origin
        };
        let url = crate::broker::fill(origin, &op.route, |_| None)?;
        let url = manifest::endpoint(url.as_str())?;
        ensure!(
            url.origin().ascii_serialization() == *origin && declaration.origins.contains(origin),
            "unapproved MCP origin"
        );
        if let Some(current) = &mut choice {
            ensure!(
                current.url == url && current.prefix == op.credential_prefix,
                "ambiguous MCP read endpoint"
            );
            current.regional |= regional;
            current.limit = current.limit.min(op.max_bytes);
            current.timeout = current.timeout.min(Duration::from_millis(op.timeout_ms));
        } else {
            choice = Some(Target {
                operation: operation.clone(),
                url,
                limit: op.max_bytes.min(MAX_RESPONSE),
                timeout: Duration::from_millis(op.timeout_ms).min(Duration::from_secs(5)),
                prefix: op.credential_prefix.clone(),
                regional,
            });
        }
    }
    choice.context("no reviewed MCP read endpoint")
}

pub(crate) fn available(registry: &Registry, plugin: &str) -> bool {
    target(registry, plugin, None).is_ok()
}

pub(crate) fn catalog_available(registry: &Registry, plugin: &str, saved: &Value) -> bool {
    target(registry, plugin, Some(saved)).is_ok()
}

pub(crate) struct Client {
    broker: Broker,
    target: Target,
    plugin: String,
    headers: Vec<(String, Zeroizing<String>)>,
}

impl Client {
    pub(crate) fn endpoint(&self) -> &str {
        self.target.url.as_str()
    }

    pub(crate) async fn new(broker: Broker, plugin: String) -> Result<Self> {
        Self::connect(broker, plugin, None).await
    }

    pub(crate) async fn catalog(broker: Broker, plugin: String, saved: &Value) -> Result<Self> {
        Self::connect(broker, plugin, Some(saved)).await
    }

    pub(crate) fn approval_available(&self) -> bool {
        !self.target.regional
    }

    async fn connect(broker: Broker, plugin: String, saved: Option<&Value>) -> Result<Self> {
        let target = target(&broker.registry, &plugin, saved)?;
        ensure!(
            !target.regional || broker.guard.is_some(),
            "regional catalog requires a live review guard"
        );
        let headers = credential::headers_for(
            &broker,
            broker.registry.get(&plugin)?,
            crate::broker::SHARED,
            Access::Read,
            &target.url,
            &target.operation,
        )
        .await?;
        ensure!(!headers.is_empty(), "MCP connection credential is missing");
        Ok(Self {
            broker,
            target,
            plugin,
            headers,
        })
    }

    pub(super) async fn send_catalog_read(&mut self, call: &ReadCall, id: u32) -> Result<Vec<u8>> {
        ensure!(self.broker.guard.is_some(), "missing live MCP broker guard");
        let bytes = self.send_json("tools/call", call.body(id)).await?;
        let response: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            !contains_secret(&response, &self.headers),
            "MCP provider echoed a credential"
        );
        Ok(bytes)
    }

    async fn check_live(&self) -> Result<()> {
        self.broker.accept_step().await?;
        self.broker.check_target(&self.target.url).await?;
        let live = credential::headers_for(
            &self.broker,
            self.broker.registry.get(&self.plugin)?,
            crate::broker::SHARED,
            Access::Read,
            &self.target.url,
            &self.target.operation,
        )
        .await?;
        ensure!(live == self.headers, "MCP connection credential changed");
        Ok(())
    }

    fn request(&self) -> Result<reqwest::RequestBuilder> {
        let mut request = self.broker.http.post(self.broker.wire(&self.target.url));
        for (name, value) in &self.headers {
            let mut value = reqwest::header::HeaderValue::from_str(value)?;
            value.set_sensitive(true);
            request = request.header(name.as_str(), value);
        }
        Ok(request)
    }

    pub(crate) async fn preview_catalog(&mut self) -> Result<(Vec<Tool>, bool)> {
        ensure!(self.broker.guard.is_some(), "missing MCP review guard");
        self.check_live().await?;
        if catalog_review::handshake(self).await.is_ok() {
            return Ok((
                catalog_review::list_pages(&mut catalog_review::Stateless(self)).await?,
                self.approval_available(),
            ));
        }
        // Fallback is allowed only at negotiation, not after a failed page.
        // Older-protocol inventories cannot authorize execution.
        self.check_live().await?;
        let mut peer =
            LegacyCatalog::open(self.request()?.build()?, self.target.timeout, MAX_RESPONSE)
                .await?;
        let result = catalog_review::list_pages(&mut LegacyPages {
            client: self,
            peer: &mut peer,
        })
        .await;
        // Don't send session cleanup to a connection that just failed its live guard.
        if self.check_live().await.is_ok() {
            peer.close().await;
        }
        let tools = result?;
        self.check_live().await?;
        Ok((tools, false))
    }

    async fn send_json(&mut self, method: &str, body: Value) -> Result<Vec<u8>> {
        self.check_live().await?;
        let limit = if method == "tools/list" {
            MAX_RESPONSE
        } else {
            self.target.limit
        };
        let mut send = self
            .request()?
            .timeout(self.target.timeout)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", method);
        if method == "tools/call" {
            let name = body["params"]["name"]
                .as_str()
                .context("missing approved tool name")?;
            send = send.header("Mcp-Name", name);
        }
        let response = send.json(&body).send().await?;
        ensure!(
            response.status().is_success()
                && !response.headers().contains_key("Mcp-Session-Id")
                && response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|content| content.split(';').next() == Some("application/json"))
                && response
                    .content_length()
                    .is_none_or(|length| length <= limit as u64),
            "requires bounded stateless JSON MCP response"
        );
        let mut body = vec![];
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            ensure!(
                body.len() + chunk.len() <= limit,
                "MCP review response exceeds budget"
            );
            body.extend_from_slice(&chunk);
        }
        self.broker.accept_step().await?;
        Ok(body)
    }
}

#[async_trait]
impl ApprovedTransport for Client {
    async fn send(&mut self, request: Request<'_>, id: u32) -> Result<Vec<u8>> {
        let bytes = self.send_json(request.method(), request.body(id)).await?;
        if matches!(request, Request::ToolList(_)) {
            self.check_catalog_result(&serde_json::from_slice(&bytes)?)?;
        }
        Ok(bytes)
    }
}

struct LegacyPages<'a> {
    client: &'a Client,
    peer: &'a mut LegacyCatalog,
}

#[async_trait]
impl Pages for LegacyPages<'_> {
    async fn next(&mut self, cursor: Option<&str>, _id: u32) -> Result<Value> {
        self.client.check_live().await?;
        let result = self.peer.list(cursor).await?;
        self.client.check_live().await?;
        self.client.check_catalog_result(&result)?;
        Ok(result)
    }
}

impl Client {
    fn check_catalog_result(&self, result: &Value) -> Result<()> {
        ensure!(
            serde_json::to_vec(result)?.len() <= MAX_RESPONSE,
            "MCP catalog page exceeds budget"
        );
        ensure!(
            !contains_secret(result, &self.headers),
            "MCP provider echoed a credential"
        );
        Ok(())
    }
}

fn contains_secret(data: &Value, credentials: &[(String, Zeroizing<String>)]) -> bool {
    fn carries_secret(text: &str, credentials: &[(String, Zeroizing<String>)]) -> bool {
        credentials.iter().any(|(_, credential)| {
            let raw = credential.as_str();
            (!raw.is_empty() && text.contains(raw))
                || raw
                    .split_once(' ')
                    .is_some_and(|(_, secret)| !secret.is_empty() && text.contains(secret))
        })
    }
    match data {
        Value::String(text) => carries_secret(text, credentials),
        Value::Array(items) => items.iter().any(|item| contains_secret(item, credentials)),
        Value::Object(fields) => fields.iter().any(|(key, item)| {
            carries_secret(key, credentials) || contains_secret(item, credentials)
        }),
        _ => false,
    }
}

#[cfg(test)]
mod regional_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn regional_catalog_target_is_exact_and_sentry_uses_only_its_reviewed_prefix() {
        let registry = Registry::bundled();
        assert!(target(&registry, "datadog", None).is_err());
        assert!(target(&registry, "datadog", Some(&json!({}))).is_err());
        assert!(target(&registry, "datadog", Some(&json!({"site":"unknown.test"}))).is_err());
        let us = target(&registry, "datadog", Some(&json!({"site":"datadoghq.com"}))).unwrap();
        let eu = target(&registry, "datadog", Some(&json!({"site":"datadoghq.eu"}))).unwrap();
        assert_eq!(
            us.url.as_str(),
            "https://mcp.datadoghq.com/api/unstable/mcp-server/mcp"
        );
        assert_eq!(
            eu.url.as_str(),
            "https://mcp.datadoghq.eu/api/unstable/mcp-server/mcp"
        );
        assert!(us.regional && eu.regional);
        assert_eq!(us.prefix, None);
        let sentry = target(&registry, "sentry", Some(&json!({"site":"datadoghq.eu"}))).unwrap();
        assert_eq!(sentry.url.as_str(), "https://mcp.sentry.dev/mcp");
        assert_eq!(sentry.prefix.as_deref(), Some("Sentry-Bearer "));
        assert!(!sentry.regional);
    }
}
