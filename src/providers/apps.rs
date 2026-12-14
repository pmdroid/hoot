//! Shared connection metadata and bounded JSON transport.
use super::{datadog, linear};
use crate::Operation;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
#[derive(Clone, Debug)]
pub enum Target {
    Linear(String),
    Datadog(String),
}

pub struct Summary {
    pub data: Value,
    pub link: String,
}

impl Target {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Linear(_) => "linear",
            Self::Datadog(_) => "datadog",
        }
    }
    pub fn operation(&self) -> Operation {
        match self {
            Self::Linear(_) => Operation::LinearRead,
            Self::Datadog(_) => Operation::DatadogRead,
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Linear(id) | Self::Datadog(id) => id,
        }
    }
    pub fn valid(&self) -> bool {
        match self {
            Self::Linear(id) => id == linear::WORKSPACE,
            Self::Datadog(id) => datadog::valid(id),
        }
    }
}
pub(super) async fn send(req: reqwest::RequestBuilder) -> Result<Value> {
    super::receive(req.send(), 256 * 1024, std::time::Duration::from_secs(12)).await
}
pub(super) fn label(v: &Value) -> Result<&str> {
    let s = v.as_str().context("missing label")?;
    ensure!(
        !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control),
        "invalid label"
    );
    Ok(s)
}
