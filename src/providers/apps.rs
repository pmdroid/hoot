//! Shared connection metadata and bounded JSON transport.
use super::connection;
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
            Self::Github(id) => crate::broker::connection::valid_resource("github", id),
        }
    }
}
// The tracing subscriber in the log redaction test is thread-local. Avoid
// concurrent first registration of its callsite from another test runtime.
#[cfg(test)]
pub(crate) static LOG_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
