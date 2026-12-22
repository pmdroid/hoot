//! Admin-only HTTP client for fixed MCP review methods.
//! This client does not use or modify the model-facing MCP dispatcher.
use super::skill_review::{ApprovedTransport, MAX_RESPONSE, Request};
use crate::broker::{Access, Broker, Registry, credential, manifest};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use futures_util::StreamExt;
use std::time::Duration;
use url::Url;
use zeroize::Zeroizing;

struct Target {
    operation: String,
    url: Url,
    limit: usize,
    timeout: Duration,
    prefix: Option<String>,
}

fn target(registry: &Registry, plugin: &str) -> Result<Target> {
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
            || !op.regions.is_empty()
            || !op.query.is_empty()
            || !manifest::placeholders(&op.route)?.is_empty()
        {
            continue;
        }
        let url = crate::broker::fill(&op.origin, &op.route, |_| None)?;
        let url = manifest::endpoint(url.as_str())?;
        ensure!(
            declaration
                .origins
                .contains(&url.origin().ascii_serialization()),
            "unapproved MCP origin"
        );
        if let Some(current) = &mut choice {
            ensure!(
                current.url == url && current.prefix == op.credential_prefix,
                "ambiguous MCP read endpoint"
            );
            current.limit = current.limit.min(op.max_bytes);
            current.timeout = current.timeout.min(Duration::from_millis(op.timeout_ms));
        } else {
            choice = Some(Target {
                operation: operation.clone(),
                url,
                limit: op.max_bytes.min(MAX_RESPONSE),
                timeout: Duration::from_millis(op.timeout_ms).min(Duration::from_secs(5)),
                prefix: op.credential_prefix.clone(),
            });
        }
    }
    choice.context("no reviewed MCP read endpoint")
}

pub(crate) fn available(registry: &Registry, plugin: &str) -> bool {
    target(registry, plugin).is_ok()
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
        let target = target(&broker.registry, &plugin)?;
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
}

#[async_trait]
impl ApprovedTransport for Client {
    async fn send(&mut self, request: Request<'_>, id: u32) -> Result<Vec<u8>> {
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
        let mut send = self
            .broker
            .http
            .post(self.broker.wire(&self.target.url)?)
            .timeout(self.target.timeout)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", request.method());
        for (name, value) in &self.headers {
            let mut value = reqwest::header::HeaderValue::from_str(value)?;
            value.set_sensitive(true);
            send = send.header(name.as_str(), value);
        }
        let response = send.json(&request.body(id)).send().await?;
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
                    .is_none_or(|length| length <= self.target.limit as u64),
            "requires bounded stateless JSON MCP response"
        );
        let mut body = vec![];
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            ensure!(
                body.len() + chunk.len() <= self.target.limit,
                "MCP review response exceeds budget"
            );
            body.extend_from_slice(&chunk);
        }
        self.broker.accept_step().await?;
        Ok(body)
    }
}
