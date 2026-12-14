//! Explicit opt-in for repeatable reads. No blanket HTTP retries on mutations.
use anyhow::{Result, anyhow};
use reqwest::{RequestBuilder, Response};
use serde_json::Value;
use std::time::Duration;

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
pub async fn wait(operation: &'static str, attempt: usize, Temporary(minimum): Temporary) -> bool {
    if attempt >= 3 || minimum > Duration::from_secs(5) {
        return false;
    }
    let backoff =
        Duration::from_millis(200 * (1 << (attempt - 1)) + u64::from(rand::random::<u8>()) / 2);
    let delay = minimum.max(backoff);
    tracing::info!(
        operation,
        attempt,
        delay_ms = delay.as_millis() as u64,
        "retrying temporary provider failure"
    );
    tokio::time::sleep(delay).await;
    true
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
        let result = super::receive_page(request.send(), limit, Duration::from_secs(12))
            .await
            .and_then(|(data, link)| {
                if (operation == "linear" && graphql_error(&data))
                    || (operation == "slack"
                        && matches!(
                            data["error"].as_str(),
                            Some(
                                "ratelimited"
                                    | "internal_error"
                                    | "service_unavailable"
                                    | "request_timeout"
                            )
                        ))
                {
                    return Err(temporary());
                }
                Ok((data, link))
            });
        if let Err(e) = &result
            && let Some(temp) = e.downcast_ref::<Temporary>()
            && wait(operation, attempt, *temp).await
        {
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
                        1 => (
                            200,
                            serde_json::json!({"errors":[{"extensions":{"code":"RATELIMITED"}}]}),
                        ),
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
        let call = |op| super::super::apps::logged("linear", op, client.post(&url), Ok);
        assert_eq!(call("projects").await?["ok"], true);
        assert!(call("projects").await.is_err());
        assert!(call("issueCreate").await.is_err());
        assert_eq!(count.load(Ordering::Relaxed), 5);
        assert!(!wait("test", 1, Temporary(Duration::from_secs(30))).await);
        server.abort();
        Ok(())
    }
}
