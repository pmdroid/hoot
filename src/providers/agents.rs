//! Cloud agent transport. The spec fixes the origin, paths and extra headers,
//! so neither the model nor the plugin can choose a URL or a header. A launch
//! is one POST that is never retried. A status update is the contract's fixed
//! GETs in order, each retried only for transient failures.
use std::time::Duration;

use anyhow::{Result, ensure};
use serde_json::Value;

use super::{Client, read_json};
#[cfg(test)]
use crate::agents::fixture;
use crate::agents::{LaunchError, RemoteIds, Spec};

const MAX_RESPONSE: usize = 256 * 1024;

/// The contract's reviewed, non-secret headers. Names that could carry a
/// credential or reroute the request were refused when the contract loaded.
fn headers(mut request: reqwest::RequestBuilder, spec: &Spec) -> reqwest::RequestBuilder {
    for (name, value) in &spec.headers {
        request = request.header(name, value);
    }
    request
}

fn origin<'a>(client: &'a Client, spec: &'a Spec) -> &'a str {
    #[cfg(test)]
    if let Some(endpoint) = &client.agents_endpoint {
        return endpoint;
    }
    let _ = client;
    &spec.api
}

pub(super) async fn start(
    client: &Client,
    spec: &'static Spec,
    key: &str,
    idempotency: &str,
    body: &Value,
) -> Result<Value, LaunchError> {
    if key.trim().is_empty() || !body.is_object() {
        return Err(LaunchError::Rejected);
    }
    // Nothing was sent if no slot is free.
    let _slot = client
        .slots
        .try_acquire()
        .map_err(|_| LaunchError::Rejected)?;
    let request = headers(
        client
            .http
            .post(format!("{}{}", origin(client, spec), spec.start)),
        spec,
    )
    .bearer_auth(key)
    .header("Idempotency-Key", idempotency)
    .json(body);
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(Duration::from_secs(20), async {
        let response = request.send().await.map_err(|e| {
            // A connection that never opened cannot have launched anything.
            if e.is_connect() || e.is_builder() {
                LaunchError::Rejected
            } else {
                LaunchError::Unknown
            }
        })?;
        let status = response.status();
        if status.is_client_error() {
            return Err(LaunchError::Rejected);
        }
        if !status.is_success() {
            return Err(LaunchError::Unknown);
        }
        // The provider accepted the request. A broken body is still ambiguous.
        read_json(response, MAX_RESPONSE)
            .await
            .map_err(|_| LaunchError::Unknown)
    })
    .await
    .unwrap_or(Err(LaunchError::Unknown));
    // Never log request or response data, which hold the prompt and results.
    tracing::info!(
        provider = %spec.id,
        elapsed_ms = started.elapsed().as_millis() as u64,
        outcome = match &outcome {
            Ok(_) => "accepted",
            Err(LaunchError::Rejected) => "rejected",
            Err(LaunchError::Unknown) => "unknown",
        },
        "cloud agent start"
    );
    outcome
}

pub(super) async fn status(
    client: &Client,
    spec: &'static Spec,
    key: &str,
    ids: &RemoteIds,
) -> Result<Vec<Value>> {
    let paths = spec.status_paths(ids);
    ensure!(paths.is_some(), "invalid remote IDs");
    let mut out = Vec::new();
    for path in paths.unwrap_or_default() {
        let url = format!("{}{path}", origin(client, spec));
        let request = headers(client.http.get(url), spec);
        out.push(
            client
                .request("agent.status", request, key, MAX_RESPONSE)
                .await?,
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    async fn serve(router: Router) -> (Client, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut client = super::super::new(reqwest::Client::builder().no_proxy().build().unwrap());
        client.agents_endpoint = Some(url);
        (client, server)
    }

    #[tokio::test]
    async fn launch_is_sent_once_with_the_key_and_idempotency_header() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let router = Router::new().route(
            "/v1/tasks",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let n = seen.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-agent-key");
                    assert_eq!(headers["idempotency-key"], "launch-1");
                    assert_eq!(headers["fixture-version"], "tasks=v1");
                    assert_eq!(body["instructions"], "Fix it");
                    match n {
                        0 => (StatusCode::OK, Json(json!({"id":"t1","state":"QUEUED"}))),
                        1 => (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({}))),
                        2 => (StatusCode::TOO_MANY_REQUESTS, Json(json!({}))),
                        _ => (StatusCode::BAD_GATEWAY, Json(json!({}))),
                    }
                }
            }),
        );
        let (client, server) = serve(router).await;
        let body = json!({"instructions":"Fix it","repository":"acme/shop"});
        let send = || start(&client, fixture(), "fixture-agent-key", "launch-1", &body);
        assert_eq!(send().await.unwrap()["id"], "t1");
        assert_eq!(send().await.unwrap_err(), LaunchError::Rejected);
        assert_eq!(send().await.unwrap_err(), LaunchError::Rejected);
        // A server error may hide a started task. It is never retried.
        assert_eq!(send().await.unwrap_err(), LaunchError::Unknown);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        server.abort();
    }

    #[tokio::test]
    async fn status_reads_follow_nested_paths_and_retry_transient_failures_only() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (runs, items) = (calls.clone(), calls.clone());
        let router = Router::new()
            .route(
                "/v1/tasks/{task}/runs/{run}",
                get(
                    move |headers: HeaderMap,
                          axum::extract::Path((task, run)): axum::extract::Path<(
                        String,
                        String,
                    )>| {
                        let n = runs.fetch_add(1, Ordering::SeqCst);
                        async move {
                            assert_eq!((task.as_str(), run.as_str()), ("t1", "r1"));
                            assert_eq!(headers["fixture-version"], "tasks=v1");
                            assert_eq!(headers["authorization"], "Bearer fixture-agent-key");
                            if n == 0 {
                                (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})))
                            } else {
                                (StatusCode::OK, Json(json!({"state":"RUNNING"})))
                            }
                        }
                    },
                ),
            )
            .route(
                "/v1/tasks/{task}/runs/{run}/items",
                get(move |headers: HeaderMap| {
                    items.fetch_add(1, Ordering::SeqCst);
                    async move {
                        assert_eq!(headers["fixture-version"], "tasks=v1");
                        Json(json!({"data":[]}))
                    }
                }),
            );
        let (client, server) = serve(router).await;
        let ids = |pairs: &[(&str, &str)]| -> RemoteIds {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let data = status(
            &client,
            fixture(),
            "fixture-agent-key",
            &ids(&[("task", "t1"), ("run", "r1")]),
        )
        .await
        .unwrap();
        // One response per declared path, in order.
        assert_eq!(data, [json!({"state":"RUNNING"}), json!({"data":[]})]);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        // IDs can never change the path, and must match the placeholders.
        for bad in [
            ids(&[("task", "../admin"), ("run", "r1")]),
            ids(&[("task", "t1"), ("run", "r1/items")]),
            ids(&[("task", "t1")]),
            ids(&[("task", "t1"), ("run", "r1"), ("extra", "x")]),
            ids(&[("task", "t1"), ("other", "r1")]),
        ] {
            assert!(
                status(&client, fixture(), "fixture-agent-key", &bad)
                    .await
                    .is_err()
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[tokio::test]
    async fn unreachable_provider_means_nothing_launched() {
        let mut client = super::super::new(reqwest::Client::builder().no_proxy().build().unwrap());
        // A closed port refuses the connection before any request is sent.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        client.agents_endpoint = Some(format!("http://{}", listener.local_addr().unwrap()));
        drop(listener);
        let outcome = start(&client, fixture(), "k".repeat(20).as_str(), "x", &json!({})).await;
        assert_eq!(outcome.unwrap_err(), LaunchError::Rejected);
    }
}
