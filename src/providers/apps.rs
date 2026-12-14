//! Shared connection metadata and bounded JSON transport.
use super::{datadog, linear};
use crate::Operation;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
#[derive(Clone, Debug)]
pub enum Target {
    Linear(String),
    Datadog(String),
    Github(String),
}

pub struct Summary {
    pub data: Value,
    pub link: String,
}

impl Target {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Linear(_) => "linear",
            Self::Github(_) => "github",
            Self::Datadog(_) => "datadog",
        }
    }
    pub fn operation(&self) -> Operation {
        match self {
            Self::Linear(_) => Operation::LinearRead,
            Self::Github(_) => Operation::GithubRead,
            Self::Datadog(_) => Operation::DatadogRead,
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Linear(id) | Self::Datadog(id) => id,
            Self::Github(id) => id,
        }
    }
    pub fn valid(&self) -> bool {
        match self {
            Self::Linear(id) => id == linear::WORKSPACE,
            Self::Github(id) => super::github::owner(id),
            Self::Datadog(id) => datadog::valid(id),
        }
    }
}
pub(super) async fn send(req: reqwest::RequestBuilder) -> Result<Value> {
    super::receive(req.send(), 256 * 1024, std::time::Duration::from_secs(12)).await
}
// Operation names are compile-time constants. Never log request or response data.
pub(super) async fn logged(
    provider: &'static str,
    operation: &'static str,
    req: reqwest::RequestBuilder,
    validate: impl FnOnce(Value) -> Result<Value>,
) -> Result<Value> {
    let start = std::time::Instant::now();
    let safe = match provider {
        "linear" => matches!(
            operation,
            "access"
                | "issue"
                | "projects"
                | "teams"
                | "project"
                | "team"
                | "open_issues"
                | "search"
                | "target"
        ),
        "datadog" => matches!(
            operation,
            "validate" | "monitors" | "metrics" | "logs" | "traces"
        ),
        "github" => !matches!(operation, "oauth" | "installation_token"),
        _ => false,
    };
    let result = if safe {
        super::retry::read(
            provider,
            req,
            if provider == "github" {
                2 * 1024 * 1024
            } else {
                256 * 1024
            },
        )
        .await
    } else {
        send(req).await
    }
    .and_then(validate);
    let empty = result.as_ref().ok().and_then(|v| {
        let field = match (provider, operation) {
            ("linear", "projects" | "project") => "projects",
            ("linear", "teams" | "team") => "teams",
            ("linear", "search" | "open_issues") => "issues",
            _ => return None,
        };
        v[field]["nodes"].as_array().map(Vec::is_empty)
    });
    tracing::info!(
        provider,
        operation,
        elapsed_ms = start.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        empty,
        "provider request"
    );
    result
}
pub(super) fn label(v: &Value) -> Result<&str> {
    let s = v.as_str().context("missing label")?;
    ensure!(
        !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control),
        "invalid label"
    );
    Ok(s)
}

// The tracing subscriber in the log redaction test is thread-local. Avoid
// concurrent first registration of its callsite from another test runtime.
#[cfg(test)]
pub(crate) static LOG_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
