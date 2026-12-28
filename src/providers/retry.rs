//! Explicit opt-in for repeatable reads. No blanket HTTP retries on mutations.
use anyhow::{Result, anyhow};
use reqwest::{RequestBuilder, Response};
use serde_json::Value;
use std::time::Duration;

use crate::diag::{Class, Fault};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Temporary(pub Duration);
impl std::fmt::Display for Temporary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("temporary provider failure")
    }
}
impl std::error::Error for Temporary {}
pub fn temporary() -> anyhow::Error {
    Temporary(Duration::ZERO).into()
}
pub fn status(code: u64) -> bool {
    matches!(code, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}
pub fn after(response: &Response) -> Duration {
    let Some(value) = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
    else {
        return Duration::ZERO;
    };
    after_value(value)
}

pub(crate) fn after_value(value: &str) -> Duration {
    if let Ok(seconds) = value.parse() {
        return Duration::from_secs(seconds);
    }
    chrono::DateTime::parse_from_rfc2822(value)
        .map(|when| {
            (when.to_utc() - chrono::Utc::now())
                .to_std()
                .unwrap_or_default()
        })
        .unwrap_or(Duration::MAX)
}
const LONGEST_BUSY_PAUSE: Duration = Duration::from_secs(60);
const PATIENCE: Duration = Duration::from_secs(10 * 60);

pub(crate) fn busy_pause(attempt: usize, waited: Duration, asked: Duration) -> Option<Duration> {
    #[cfg(test)]
    if let Ok(tries) = BUSY_TRIES.try_with(|tries| *tries) {
        return (attempt < tries).then_some(asked);
    }
    let growing =
        Duration::from_secs(5 << attempt.saturating_sub(1).min(4)).min(LONGEST_BUSY_PAUSE);
    (waited < PATIENCE).then(|| asked.max(growing))
}

/// The deadline for one provider attempt, headers and body included.
pub(crate) fn deadline() -> Duration {
    #[cfg(test)]
    if let Ok(d) = DEADLINE.try_with(|d| *d) {
        return d;
    }
    Duration::from_secs(12)
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static BUSY_TRIES: usize;
}

#[cfg(test)]
tokio::task_local! {
    /// A shorter per-attempt deadline for timeout tests.
    pub(crate) static DEADLINE: Duration;
}

/// Wait before another attempt, or decide to give up. `reason` is the safe
/// class label of the failure. Both decisions are logged.
pub async fn wait(
    operation: &'static str,
    attempt: usize,
    after: Temporary,
    reason: &'static str,
) -> bool {
    wait_within(operation, attempt, after, reason, Duration::from_secs(5)).await
}

pub(crate) async fn wait_within(
    operation: &'static str,
    attempt: usize,
    Temporary(minimum): Temporary,
    reason: &'static str,
    longest: Duration,
) -> bool {
    let (provider, operation) = crate::diag::split(operation);
    let limit = if attempt >= 3 {
        Some("attempts")
    } else if minimum > longest {
        Some("retry_after")
    } else {
        None
    };
    if let Some(limit) = limit {
        tracing::warn!(
            event = "provider.retry",
            provider,
            operation,
            attempt,
            decision = "give_up",
            reason,
            limit,
            delay_ms = u64::try_from(minimum.as_millis()).unwrap_or(u64::MAX),
            "giving up on temporary provider failure"
        );
        return false;
    }
    let backoff =
        Duration::from_millis(200 * (1 << (attempt - 1)) + u64::from(rand::random::<u8>()) / 2);
    let delay = minimum.max(backoff);
    tracing::info!(
        event = "provider.retry",
        provider,
        operation,
        attempt,
        decision = "retry",
        reason,
        delay_ms = delay.as_millis() as u64,
        "retrying temporary provider failure"
    );
    tokio::time::sleep(delay).await;
    true
}

/// Rate limits and outages reported as GraphQL errors, often with HTTP 200.
pub(crate) fn graphql_class(data: &Value) -> crate::diag::Class {
    let limited = data["errors"].as_array().is_some_and(|errors| {
        errors.iter().any(|e| {
            matches!(
                e["extensions"]["code"].as_str(),
                Some("RATELIMITED" | "RATE_LIMITED")
            )
        })
    });
    if limited {
        crate::diag::Class::RateLimited
    } else {
        crate::diag::Class::Unavailable
    }
}
pub fn graphql_error(data: &Value) -> bool {
    data["errors"].as_array().is_some_and(|errors| {
        !errors.is_empty()
            && errors.iter().all(|e| {
                matches!(
                    e["extensions"]["code"].as_str(),
                    Some(
                        "RATELIMITED"
                            | "RATE_LIMITED"
                            | "INTERNAL_SERVER_ERROR"
                            | "SERVICE_UNAVAILABLE"
                            | "TIMEOUT"
                    )
                )
            })
    })
}
pub async fn read(operation: &'static str, req: RequestBuilder, limit: usize) -> Result<Value> {
    Ok(read_page(operation, req, limit).await?.0)
}

pub(super) async fn read_page(
    operation: &'static str,
    req: RequestBuilder,
    limit: usize,
) -> Result<(Value, Option<reqwest::header::HeaderValue>)> {
    let mut attempt = 1;
    loop {
        let request = req
            .try_clone()
            .ok_or_else(|| anyhow!("cannot repeat read"))?;
        let result = super::receive_page(request.send(), limit, deadline(), false)
            .await
            .and_then(|(data, link)| {
                let class = if operation == "slack" {
                    match data["error"].as_str() {
                        Some("ratelimited") => Some(Class::RateLimited),
                        Some("internal_error" | "service_unavailable" | "request_timeout") => {
                            Some(Class::Unavailable)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(class) = class {
                    return Err(temporary()
                        .context(Fault::new(class, "temporary provider failure").status(200)));
                }
                Ok((data, link))
            });
        if let Err(e) = &result
            && let Some(temp) = e.downcast_ref::<Temporary>()
        {
            let class = crate::diag::classify(e).0;
            let retry = if operation == "slack"
                && class == Class::RateLimited
                && crate::policy::audience::deadline().is_some()
            {
                crate::policy::audience::wait(attempt, temp.0).await
            } else {
                wait(operation, attempt, *temp, class.label()).await
            };
            if !retry {
                return result;
            }
            attempt += 1;
        } else {
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    #[tokio::test]
    async fn retries_safe_reads_only() -> Result<()> {
        let _guard = crate::providers::apps::LOG_TEST.lock().await;
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = Router::new().route(
            "/",
            post(move || {
                let i = calls.fetch_add(1, Ordering::Relaxed);
                async move {
                    let (status, body) = match i {
                        0 => (429, serde_json::json!({})),
                        1 => (503, serde_json::json!({})),
                        2 => (200, serde_json::json!({"ok":true})),
                        3 => (403, serde_json::json!({})),
                        _ => (503, serde_json::json!({})),
                    };
                    (reqwest::StatusCode::from_u16(status).unwrap(), Json(body))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build()?;
        let call = || read("test.validate", client.post(&url), 256 * 1024);
        assert_eq!(call().await?["ok"], true);
        assert!(call().await.is_err());
        assert_eq!(count.load(Ordering::Relaxed), 4);
        assert!(
            !wait(
                "test",
                1,
                Temporary(Duration::from_secs(30)),
                "rate_limited"
            )
            .await
        );
        server.abort();
        Ok(())
    }
}

#[cfg(test)]
mod patience_tests {
    use super::*;

    #[test]
    fn a_busy_model_is_waited_for_up_to_ten_minutes() {
        let pause = |attempt, waited| {
            busy_pause(attempt, Duration::from_secs(waited), Duration::ZERO).map(|p| p.as_secs())
        };
        assert_eq!(pause(1, 0), Some(5));
        assert_eq!(pause(3, 30), Some(20));
        assert_eq!(pause(40, 599), Some(60));
        assert_eq!(pause(12, 600), None);
    }
}
