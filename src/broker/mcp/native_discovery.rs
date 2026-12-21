//! Native MCP connections can discover a catalog without an uploaded plugin.
//! This API exposes only discovery and never installs or invokes a tool.
use super::{
    catalog_review::{self, PageSource, Tool},
    hosted::{HootClient, LATEST, PREVIOUS},
    native_draft::PinnedTarget,
    skill_review::MAX_RESPONSE,
};
use crate::broker::Guard;
use anyhow::{Context, Result, ensure};
use futures_util::stream::BoxStream;
use mcp_http::header::{HeaderMap, HeaderName, HeaderValue};
use rig_rmcp::McpConnection;
use rmcp::{
    model::{ClientJsonRpcMessage, ClientRequest, ServerResult},
    service::{ClientLifecycleMode, ClientServiceExt},
    transport::{
        StreamableHttpClientTransport,
        streamable_http_client::{
            SseError, StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
            StreamableHttpResponseLimits,
        },
    },
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use url::Url;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize)]
pub(crate) struct CatalogPreview {
    pub(crate) tools: Vec<Tool>,
    pub(crate) fingerprint: String,
}

/// The guard must check the active workspace administrator, exact connection
/// revision/current credential, and workspace egress policy for this URL. The
/// target was separately admitted after resolving the entire fresh DNS answer.
pub(crate) async fn list(
    id: Uuid,
    revision: i64,
    target: &PinnedTarget,
    credentials: HeaderMap,
    guard: Arc<dyn Guard>,
) -> Result<CatalogPreview> {
    let endpoint = target.endpoint();
    tokio::time::timeout(TIMEOUT, async {
        check(guard.as_ref(), endpoint).await?;
        let transport =
            target.transport_with(credentials.clone(), TIMEOUT, MAX_RESPONSE, |http| {
                GuardedHttp {
                    http,
                    endpoint: endpoint.clone(),
                    guard: guard.clone(),
                }
            })?;
        let tools = list_on(transport, endpoint, &credentials, guard.as_ref()).await?;
        let fingerprint = catalog_review::fingerprint(
            &tools,
            &json!({"native_connection":id,"revision":revision,"endpoint":endpoint.as_str()}),
        )?;
        check(guard.as_ref(), endpoint).await?;
        Ok(CatalogPreview { tools, fingerprint })
    })
    .await
    .context("MCP discovery timed out")?
}

async fn check(guard: &dyn Guard, endpoint: &Url) -> Result<()> {
    guard.check().await?;
    guard.check_target(endpoint).await
}

async fn list_on(
    transport: StreamableHttpClientTransport<GuardedHttp>,
    endpoint: &Url,
    credentials: &HeaderMap,
    guard: &dyn Guard,
) -> Result<Vec<Tool>> {
    ensure!(
        credentials
            .values()
            .all(|value| value.is_sensitive() && value.to_str().is_ok()),
        "invalid sensitive MCP credential"
    );
    check(guard, endpoint).await?;
    let mut info = rig_rmcp::client_config("Hoot", env!("CARGO_PKG_VERSION"));
    info.protocol_version = PREVIOUS;
    info.capabilities = Default::default();
    let peer = HootClient(info)
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Auto {
                preferred_versions: vec![LATEST],
                legacy_version: Some(PREVIOUS),
            },
        )
        .await
        .map_err(|_| anyhow::anyhow!("could not negotiate MCP catalog"))?;
    ensure!(
        peer.peer_info().is_some_and(|info| {
            (info.protocol_version == LATEST || info.protocol_version == PREVIOUS)
                && info.capabilities.tools.is_some()
        }),
        "server has not negotiated MCP tools"
    );
    let peer = McpConnection::new(peer);
    let items = catalog_review::list_pages(&mut Pages {
        endpoint,
        credentials,
        guard,
        peer: &peer,
    })
    .await;
    // A denied or replaced revision must not send any further requests.
    check(guard, endpoint).await?;
    let _ = tokio::time::timeout(Duration::from_millis(250), peer.close()).await;
    check(guard, endpoint).await?;
    items
}

// rmcp owns the lifecycle and can issue several network frames before it
// returns a peer. Check each HTTP frame, not just before initialize/list.
#[derive(Clone)]
struct GuardedHttp {
    http: mcp_http::Client,
    endpoint: Url,
    guard: Arc<dyn Guard>,
}

type Headers = HashMap<HeaderName, HeaderValue>;
type HttpError = StreamableHttpError<mcp_http::Error>;
type SseStream = BoxStream<'static, Result<sse_stream::Sse, SseError>>;

impl GuardedHttp {
    async fn allowed(&self, uri: &str, auth_header: Option<&str>) -> Result<(), HttpError> {
        if uri != self.endpoint.as_str()
            || auth_header.is_some()
            || check(self.guard.as_ref(), &self.endpoint).await.is_err()
        {
            return Err(StreamableHttpError::UnexpectedServerResponse(
                "MCP connection authorization changed".into(),
            ));
        }
        Ok(())
    }
}

impl StreamableHttpClient for GuardedHttp {
    type Error = mcp_http::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: Headers,
    ) -> Result<StreamableHttpPostResponse, HttpError> {
        self.post_message_with_response_limits(
            uri,
            message,
            session_id,
            auth_header,
            custom_headers,
            StreamableHttpResponseLimits::default(),
        )
        .await
    }

    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: Headers,
        mut limits: StreamableHttpResponseLimits,
    ) -> Result<StreamableHttpPostResponse, HttpError> {
        let method = serde_json::to_value(&message)?;
        if !matches!(
            method["method"].as_str(),
            Some("server/discover" | "initialize" | "notifications/initialized" | "tools/list")
        ) {
            return Err(StreamableHttpError::UnexpectedServerResponse(
                "not a catalog discovery frame".into(),
            ));
        }
        self.allowed(&uri, auth_header.as_deref()).await?;
        limits.max_sse_event_size = limits.max_sse_event_size.min(MAX_RESPONSE);
        limits.max_json_response_size = limits.max_json_response_size.min(MAX_RESPONSE);
        limits.max_error_response_size = 0;
        self.http
            .post_message_with_response_limits(
                uri,
                message,
                session_id,
                None,
                custom_headers,
                limits,
            )
            .await
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        auth_header: Option<String>,
        custom_headers: Headers,
    ) -> Result<(), HttpError> {
        self.allowed(&uri, auth_header.as_deref()).await?;
        self.http
            .delete_session(uri, session_id, None, custom_headers)
            .await
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: Headers,
    ) -> Result<SseStream, HttpError> {
        self.get_stream_with_max_sse_event_size(
            uri,
            session_id,
            last_event_id,
            auth_header,
            custom_headers,
            MAX_RESPONSE,
        )
        .await
    }

    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: Headers,
        max_sse_event_size: usize,
    ) -> Result<SseStream, HttpError> {
        self.allowed(&uri, auth_header.as_deref()).await?;
        self.http
            .get_stream_with_max_sse_event_size(
                uri,
                session_id,
                last_event_id,
                None,
                custom_headers,
                max_sse_event_size.min(MAX_RESPONSE),
            )
            .await
    }
}

struct Pages<'a> {
    endpoint: &'a Url,
    credentials: &'a HeaderMap,
    guard: &'a dyn Guard,
    peer: &'a McpConnection,
}

#[async_trait::async_trait]
impl PageSource for Pages<'_> {
    async fn next(&mut self, cursor: Option<&str>, _id: u32) -> Result<Value> {
        check(self.guard, self.endpoint).await?;
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor":cursor}));
        let request = serde_json::from_value::<ClientRequest>(
            json!({"method":"tools/list","params":params}),
        )?;
        ensure!(
            matches!(request, ClientRequest::ListToolsRequest(_)),
            "invalid MCP discovery request"
        );
        let result = self
            .peer
            .peer()
            .send_request(request)
            .await
            // Remote errors might contain the credential or reflected input.
            .map_err(|_| anyhow::anyhow!("MCP catalog request failed"))?;
        check(self.guard, self.endpoint).await?;
        let ServerResult::ListToolsResult(result) = result else {
            anyhow::bail!("MCP server returned invalid catalog metadata");
        };
        let result = serde_json::to_value(result)?;
        // Typed decoding loses unknown fields. Reject partial/elicitation
        // envelopes and detect secret echoes in every retained field.
        ensure!(
            result["resultType"].is_null() || result["resultType"] == "complete",
            "MCP catalog did not complete"
        );
        ensure!(
            !contains_credential(&result, self.credentials),
            "MCP catalog reflected a credential"
        );
        Ok(result)
    }
}

fn contains_credential(value: &Value, credentials: &HeaderMap) -> bool {
    fn contains(value: &Value, secret: &str) -> bool {
        match value {
            Value::String(text) => text.contains(secret),
            Value::Array(items) => items.iter().any(|item| contains(item, secret)),
            Value::Object(map) => map
                .iter()
                .any(|(key, item)| key.contains(secret) || contains(item, secret)),
            _ => false,
        }
    }
    credentials.values().any(|header| {
        header.to_str().is_ok_and(|full| {
            !full.is_empty()
                && (contains(value, full)
                    || full
                        .split_once(' ')
                        // Bearer and other schemes can be omitted by the echo.
                        .is_some_and(|(_, token)| !token.is_empty() && contains(value, token)))
        })
    })
}

/// Routes exercise the production paginator/HTTP guard through a synthetic
/// loopback peer without relaxing DNS or HTTPS requirements in a normal build.
#[cfg(test)]
pub(crate) async fn list_fixture(
    reviewed: &Url,
    fixture: &str,
    credentials: HeaderMap,
    guard: Arc<dyn Guard>,
) -> Result<CatalogPreview> {
    let fixture = Url::parse(fixture)?;
    ensure!(
        fixture.scheme() == "http"
            && fixture.host_str() == Some("127.0.0.1")
            && fixture.username().is_empty()
            && fixture.password().is_none()
            && fixture.query().is_none()
            && fixture.fragment().is_none(),
        "native MCP test transport must use loopback"
    );
    struct DialFixture {
        reviewed: Url,
        fixture: Url,
        live: Arc<dyn Guard>,
    }
    #[async_trait::async_trait]
    impl Guard for DialFixture {
        async fn check(&self) -> Result<()> {
            self.live.check().await
        }

        async fn check_target(&self, target: &Url) -> Result<()> {
            ensure!(*target == self.fixture, "native MCP test transport changed");
            self.live.check_target(&self.reviewed).await
        }
    }
    let guard = Arc::new(DialFixture {
        reviewed: reviewed.clone(),
        fixture: fixture.clone(),
        live: guard,
    });
    let transport = tests::test_transport(&fixture, credentials.clone(), guard.clone());
    let tools = list_on(transport, &fixture, &credentials, guard.as_ref()).await?;
    // The settings entry point replaces this with the exact receipt fingerprint.
    let fingerprint = catalog_review::fingerprint(&tools, &json!({"fixture":reviewed.as_str()}))?;
    Ok(CatalogPreview { tools, fingerprint })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::{HeaderMap as Incoming, Method, StatusCode},
        response::IntoResponse,
        routing::any,
    };
    use mcp_http::header::HeaderValue;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct Active(AtomicBool);

    #[async_trait::async_trait]
    impl Guard for Active {
        async fn check(&self) -> Result<()> {
            ensure!(self.0.load(Ordering::SeqCst), "connection revision changed");
            Ok(())
        }
    }

    fn credentials() -> HeaderMap {
        let mut headers = HeaderMap::new();
        let mut token = HeaderValue::from_static("Bearer fixture-token-local");
        token.set_sensitive(true);
        headers.insert("authorization", token);
        headers
    }

    async fn serve(app: Router) -> (Url, tokio::task::JoinHandle<()>) {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Url::parse(&format!("http://{}/mcp", socket.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        (endpoint, server)
    }

    pub(super) fn test_transport(
        endpoint: &Url,
        headers: HeaderMap,
        guard: Arc<dyn Guard>,
    ) -> StreamableHttpClientTransport<GuardedHttp> {
        // Loopback tests bypass the production client builder.
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let http = mcp_http::Client::builder()
            .no_proxy()
            .redirect(mcp_http::redirect::Policy::none())
            .retry(mcp_http::retry::never())
            .default_headers(headers)
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        StreamableHttpClientTransport::with_client(
            GuardedHttp {
                http,
                endpoint: endpoint.clone(),
                guard,
            },
            StreamableHttpClientTransportConfig::with_uri(endpoint.as_str())
                .max_json_response_size(MAX_RESPONSE)
                .max_sse_event_size(MAX_RESPONSE)
                .max_error_response_size(0)
                .reinit_on_expired_session(false),
        )
    }

    #[tokio::test]
    async fn native_catalog_lists_two_pages_without_invoking_or_leaking_credentials() {
        for (echo, revoke) in [(false, false), (true, false), (false, true)] {
            let active = Arc::new(Active(AtomicBool::new(true)));
            let guard = active.clone();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let observed = seen.clone();
            let app = Router::new().route(
                "/mcp",
                any(move |method: Method, headers: Incoming, bytes: axum::body::Bytes| {
                    let observed = observed.clone();
                    let active = active.clone();
                    async move {
                        if method != Method::POST {
                            return StatusCode::METHOD_NOT_ALLOWED.into_response();
                        }
                        assert_eq!(headers["authorization"], "Bearer fixture-token-local");
                        let rpc: Value = serde_json::from_slice(&bytes).unwrap();
                        let rpc_method = rpc["method"].as_str().unwrap();
                        observed.lock().unwrap().push(rpc_method.to_owned());
                        let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                        match rpc_method {
                            "server/discover" => StatusCode::BAD_REQUEST.into_response(),
                            "initialize" => {
                                assert!(
                                    rpc["params"]["capabilities"]["elicitation"].is_null()
                                );
                                (
                                    [("Mcp-Session-Id", "native-session")],
                                    Json(reply(json!({
                                        "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                        "serverInfo":{"name":"fixture","version":"1"}
                                    }))),
                                )
                                    .into_response()
                            }
                            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                            "tools/list" if rpc["params"]["cursor"].is_null() => {
                                assert_eq!(headers["mcp-session-id"], "native-session");
                                assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
                                (
                                    [("content-type", "text/event-stream")],
                                    format!("data: {}\n\n", reply(json!({"tools":[],"nextCursor":"page2"}))),
                                )
                                    .into_response()
                            }
                            "tools/list" => {
                                assert_eq!(headers["mcp-session-id"], "native-session");
                                assert_eq!(rpc["params"]["cursor"], "page2");
                                if revoke {
                                    active.0.store(false, Ordering::SeqCst);
                                }
                                Json(reply(json!({"tools":[{
                                    "name":"fixture_tool","inputSchema":{"type":"object"},
                                    "description":if echo {"reflected fixture-token-local"} else {"Plain fixture metadata"}
                                }]}))).into_response()
                            }
                            other => panic!("unexpected discovery request {other}"),
                        }
                    }
                }),
            );
            let (endpoint, server) = serve(app).await;
            let headers = credentials();
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                list_on(
                    test_transport(&endpoint, headers.clone(), guard.clone()),
                    &endpoint,
                    &headers,
                    guard.as_ref(),
                ),
            )
            .await
            .unwrap();
            if echo {
                assert_eq!(
                    result.err().unwrap().to_string(),
                    "MCP catalog reflected a credential"
                );
            } else if revoke {
                assert_eq!(
                    result.err().unwrap().to_string(),
                    "connection revision changed"
                );
            } else {
                let tools = serde_json::to_value(result.unwrap()).unwrap();
                assert_eq!(tools[0]["name"], "fixture_tool");
                assert_eq!(tools[0]["input_schema"]["type"], "object");
            }
            let seen = seen.lock().unwrap();
            assert_eq!(
                *seen,
                [
                    "server/discover",
                    "initialize",
                    "notifications/initialized",
                    "tools/list",
                    "tools/list"
                ]
            );
            server.abort();
        }
    }

    #[tokio::test]
    async fn native_catalog_never_follows_credential_bearing_redirects() {
        let moved = Arc::new(AtomicUsize::new(0));
        let escaped = moved.clone();
        let (other, receiver) = serve(Router::new().route(
            "/mcp",
            any(move || {
                let escaped = escaped.clone();
                async move {
                    escaped.fetch_add(1, Ordering::SeqCst);
                    StatusCode::UNAUTHORIZED
                }
            }),
        ))
        .await;
        let (endpoint, server) = serve(Router::new().route(
            "/mcp",
            any(move || {
                let other = other.clone();
                async move {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [("location", other.to_string())],
                    )
                }
            }),
        ))
        .await;
        let headers = credentials();
        let guard = Arc::new(Active(AtomicBool::new(true)));
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            list_on(
                test_transport(&endpoint, headers.clone(), guard.clone()),
                &endpoint,
                &headers,
                guard.as_ref(),
            ),
        )
        .await
        .unwrap();
        assert!(result.is_err());
        assert_eq!(moved.load(Ordering::SeqCst), 0);
        server.abort();
        receiver.abort();
    }

    #[tokio::test]
    async fn native_catalog_stops_before_next_handshake_frame_after_revocation() {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let observed = Arc::new(Mutex::new(Vec::new()));
        let handler_started = started.clone();
        let handler_release = release.clone();
        let seen = observed.clone();
        let (endpoint, server) = serve(Router::new().route(
            "/mcp",
            any(move |Json(rpc): Json<Value>| {
                let started = handler_started.clone();
                let release = handler_release.clone();
                let seen = seen.clone();
                async move {
                    let method = rpc["method"].as_str().unwrap().to_owned();
                    seen.lock().unwrap().push(method.clone());
                    if method == "server/discover" {
                        started.notify_one();
                        release.notified().await;
                    }
                    StatusCode::BAD_REQUEST
                }
            }),
        ))
        .await;
        let guard = Arc::new(Active(AtomicBool::new(true)));
        let revoke = guard.clone();
        let revocation = tokio::spawn(async move {
            started.notified().await;
            revoke.0.store(false, Ordering::SeqCst);
            release.notify_one();
        });
        let headers = credentials();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            list_on(
                test_transport(&endpoint, headers.clone(), guard.clone()),
                &endpoint,
                &headers,
                guard.as_ref(),
            ),
        )
        .await
        .unwrap();
        assert!(result.is_err());
        revocation.await.unwrap();
        assert_eq!(&*observed.lock().unwrap(), &["server/discover"]);
        server.abort();
    }
}
