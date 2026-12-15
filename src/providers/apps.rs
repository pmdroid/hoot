//! Shared connection metadata and bounded JSON transport.
use super::connection;
use anyhow::Result;
use serde_json::Value;
#[derive(Clone, Debug)]
pub enum Target {
    Shared(String),
    Github(String),
}

pub struct Summary {
    pub data: Value,
    pub link: String,
}

impl Target {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Shared(_) => connection::id(),
            Self::Github(_) => "github",
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Shared(id) | Self::Github(id) => id,
        }
    }
    pub fn valid(&self) -> bool {
        match self {
            Self::Shared(id) => connection::scope().is_ok_and(|scope| *id == scope),
            Self::Github(id) => super::github::owner(id),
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
    crate::diag::provider(provider, operation, start, &result, true, safe);
    result
}
// The tracing subscriber in the log redaction test is thread-local. Avoid
// concurrent first registration of its callsite from another test runtime.
#[cfg(test)]
pub(crate) static LOG_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
