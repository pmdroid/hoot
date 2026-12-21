//! Adapt one approved Hoot operation to Rig's rmcp connection. Credentials,
//! grants and approval receipts stay outside the model-visible tool registry.
use super::super::{Declaration, Failure, Guard, Planned};
use crate::providers::retry;
use anyhow::anyhow;
use rig_rmcp::McpConnection;
use rmcp::transport::streamable_http_client::StreamableHttpError;
use rmcp::{
    RoleClient,
    model::{
        ClientConfig, ClientRequest, ClientResult, CustomRequest, ElicitationCapability,
        ProtocolVersion, ServerNotification, ServerPeerInfo, ServerRequest,
        UrlElicitationCapability,
    },
    service::{
        ClientLifecycleMode, ClientServiceExt, NotificationContext, RequestContext, ServiceError,
        serve_directly,
    },
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const LATEST: ProtocolVersion = ProtocolVersion::V_2026_07_28;
const PREVIOUS: ProtocolVersion = ProtocolVersion::V_2025_11_25;
// Limit both discovery and initialize. The SDK default also accepts older
// revisions. The server cannot initiate agent calls or approve its own input.
struct HootClient(ClientConfig);
impl rmcp::Service<RoleClient> for HootClient {
    fn get_info(&self) -> ClientConfig {
        self.0.clone()
    }
    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        std::borrow::Cow::Owned(vec![LATEST, PREVIOUS])
    }
    async fn handle_request(
        &self,
        _: ServerRequest,
        _: RequestContext<RoleClient>,
    ) -> Result<ClientResult, rmcp::ErrorData> {
        Err(rmcp::ErrorData::invalid_request(
            "Server requests are disabled",
            None,
        ))
    }
    async fn handle_notification(
        &self,
        _: ServerNotification,
        _: NotificationContext<RoleClient>,
    ) -> Result<(), rmcp::ErrorData> {
        Ok(())
    }
}

type Key = [u8; 32];
type Cache = HashMap<Key, (ProtocolVersion, Instant)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

fn invalid() -> Failure {
    Failure::Rejected(anyhow!("invalid MCP request or unsupported protocol"))
}

fn cache_key(request: &reqwest::Request, plugin: &str) -> Key {
    let mut digest = Sha256::new();
    for part in [plugin.as_bytes(), request.url().as_str().as_bytes()]
        .into_iter()
        .chain(
            request
                .headers()
                .iter()
                .filter(|(_, v)| v.is_sensitive())
                .flat_map(|(name, value)| [name.as_str().as_bytes(), value.as_bytes()]),
        )
    {
        digest.update(part.len().to_be_bytes());
        digest.update(part);
    }
    digest.finalize().into()
}

async fn connect(
    request: &reqwest::Request,
    plan: &Planned,
    key: Key,
) -> Result<McpConnection, Failure> {
    connect_with(
        request,
        plan.mcp.as_deref(),
        plan.timeout,
        plan.max_bytes,
        Some(key),
    )
    .await
}

async fn connect_with(
    request: &reqwest::Request,
    mcp: Option<&str>,
    timeout: Duration,
    max_bytes: usize,
    key: Option<Key>,
) -> Result<McpConnection, Failure> {
    // The SDK sets Accept, MCP headers, request IDs and session IDs.
    let mut headers = request.headers().clone();
    headers.remove(reqwest::header::ACCEPT);
    // Match the host's TLS backend even when MCP is the first HTTPS client.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[allow(deprecated, reason = "Use the same ring provider as the host and SQLx")]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let client = mcp_http::Client::builder()
        .https_only(!cfg!(test))
        .connect_timeout(Duration::from_secs(5))
        .user_agent(concat!("Hoot/", env!("CARGO_PKG_VERSION")))
        .default_headers(headers)
        .redirect(mcp_http::redirect::Policy::none())
        .retry(mcp_http::retry::never())
        .timeout(timeout)
        .build()
        .map_err(|_| invalid())?;
    let config = StreamableHttpClientTransportConfig::with_uri(request.url().as_str())
        .max_json_response_size(max_bytes)
        .max_sse_event_size(max_bytes)
        .max_error_response_size(0)
        .reinit_on_expired_session(false);
    let transport = StreamableHttpClientTransport::with_client(client, config);
    let mut info = rig_rmcp::client_config("Hoot", env!("CARGO_PKG_VERSION"));
    if key.is_some() {
        info.capabilities.elicitation =
            Some(ElicitationCapability::new().with_url(UrlElicitationCapability::new()));
    } else {
        info.capabilities = Default::default();
    }
    info.protocol_version = PREVIOUS;
    let info = HootClient(info);
    let cached = if key.is_none() {
        Some(PREVIOUS)
    } else if mcp == Some(super::SDK_VERSION) {
        Some(LATEST)
    } else {
        CACHE.lock().ok().and_then(|cache| {
            cache
                .get(key.as_ref()?)
                .filter(|(_, end)| *end > Instant::now())
                .map(|(v, _)| v.clone())
        })
    };
    let service = if cached == Some(LATEST) {
        serve_directly::<RoleClient, _, _, _, _>(
            info,
            transport,
            Some(ServerPeerInfo::new(LATEST, Default::default())),
        )
    } else {
        let mode = if cached == Some(PREVIOUS) {
            ClientLifecycleMode::Initialize
        } else {
            ClientLifecycleMode::Auto {
                preferred_versions: vec![LATEST],
                legacy_version: Some(PREVIOUS),
            }
        };
        info.serve_with_lifecycle(transport, mode)
            .await
            .map_err(|_| invalid())?
    };
    let peer = service.peer_info().ok_or_else(invalid)?;
    let version = &peer.protocol_version;
    if (*version != LATEST && *version != PREVIOUS)
        || (cached != Some(LATEST) && peer.capabilities.tools.is_none())
    {
        return Err(invalid());
    }
    if cached.is_none()
        && let Some(key) = key
        && let Ok(mut cache) = CACHE.lock()
    {
        let now = Instant::now();
        cache.retain(|_, (_, end)| *end > now);
        if cache.len() < 512 {
            cache.insert(key, (version.clone(), now + Duration::from_secs(900)));
        }
    }
    Ok(McpConnection::new(service))
}

// This handle cannot call remote tools or ask the agent for inputs.
pub(super) struct LegacyCatalog(McpConnection);

impl LegacyCatalog {
    pub(super) async fn open(
        request: reqwest::Request,
        timeout: Duration,
        max_bytes: usize,
    ) -> anyhow::Result<Self> {
        let connection = connect_with(&request, None, timeout, max_bytes, None).await?;
        if connection
            .peer()
            .peer_info()
            .is_none_or(|peer| peer.protocol_version != PREVIOUS)
        {
            return Err(invalid().into());
        }
        Ok(Self(connection))
    }

    pub(super) async fn list(&mut self, cursor: Option<&str>) -> anyhow::Result<Value> {
        let request = serde_json::from_value::<ClientRequest>(json!({
            "method": "tools/list",
            "params": cursor.map_or_else(|| json!({}), |cursor| json!({"cursor":cursor})),
        }))?;
        if !matches!(request, ClientRequest::ListToolsRequest(_)) {
            return Err(invalid().into());
        }
        let result = self
            .0
            .peer()
            .send_request(request)
            .await
            .map_err(transport_failure)?;
        Ok(serde_json::to_value(result)?)
    }

    pub(super) async fn close(self) {
        let _ = tokio::time::timeout(Duration::from_millis(250), self.0.close()).await;
    }
}

// Preserve the host's bounded retry policy for transient read failures.
// Never expose a transport error string, which can include the response body.
fn transport_failure(error: ServiceError) -> Failure {
    if let ServiceError::TransportSend(e) = &error
        && let Some(source) = e
            .error
            .downcast_ref::<StreamableHttpError<mcp_http::Error>>()
    {
        let delay = match source {
            StreamableHttpError::HttpStatus(status) if retry::status(status.status.into()) => Some(
                status
                    .retry_after
                    .as_deref()
                    .map(retry::after_value)
                    .unwrap_or_default(),
            ),
            StreamableHttpError::Client(e) if e.is_connect() => Some(Duration::ZERO),
            _ => None,
        };
        if let Some(delay) = delay {
            return Failure::Temporary {
                delay: retry::Temporary(delay),
                reason: None,
            };
        }
    }
    Failure::Unknown(anyhow!("MCP transport failed"))
}

#[derive(Clone, Copy)]
pub(in crate::broker) struct CatalogObservation<'a> {
    pub reads: &'a super::reads::Reads,
    pub policy: &'a super::reads::Policy,
    pub connection: &'a str,
}

impl CatalogObservation<'_> {
    async fn collect(
        &self,
        declaration: &Declaration,
        guard: Option<&dyn Guard>,
        plan: &Planned,
        connection: &McpConnection,
        first: Value,
    ) -> Result<(), Failure> {
        let mut request = plan.body.clone().ok_or_else(invalid)?;
        let mut reply = first;
        let mut seen = std::collections::BTreeSet::new();
        let first_page = request["params"]["cursor"].is_null();
        for _ in 0..super::reads::MAX_PAGES {
            self.reads.observe(
                self.policy,
                &plan.plugin,
                plan.url.as_str(),
                self.connection,
                &request,
                &reply,
            );
            // An explicit cursor continuation never starts a second background
            // walk. Existing plugin functions keep seeing their original page.
            let Some(cursor) = reply["result"]["nextCursor"].as_str().filter(|cursor| {
                first_page && !cursor.is_empty() && cursor.len() <= super::reads::MAX_CURSOR_BYTES
            }) else {
                return Ok(());
            };
            if !seen.insert(cursor.to_owned()) || seen.len() >= super::reads::MAX_PAGES {
                return Ok(());
            }
            if let Some(guard) = guard {
                guard.check().await.map_err(Failure::Rejected)?;
                guard
                    .check_target(&plan.url)
                    .await
                    .map_err(Failure::Rejected)?;
            }
            request = json!({"method":"tools/list","params":{"cursor":cursor}});
            let next =
                serde_json::from_value::<ClientRequest>(request.clone()).map_err(|_| invalid())?;
            if !matches!(next, ClientRequest::ListToolsRequest(_)) {
                return Err(invalid());
            }
            let page = connection
                .peer()
                .send_request(next)
                .await
                .map_err(transport_failure)?;
            reply = json!({"jsonrpc":"2.0","id":1,"result":page});
            super::check_reply(&reply, declaration)?;
        }
        Ok(())
    }
}

async fn dispatch(
    d: &Declaration,
    guard: Option<&dyn Guard>,
    req: &reqwest::Request,
    plan: &Planned,
    key: Key,
    end: tokio::time::Instant,
    watch: Option<CatalogObservation<'_>>,
) -> Result<Value, Failure> {
    if let Some(g) = guard {
        g.check().await.map_err(Failure::Rejected)?;
        g.check_target(&plan.url).await.map_err(Failure::Rejected)?;
    }
    let mut body = plan.body.clone().ok_or_else(invalid)?;
    let params = body["params"].as_object_mut().ok_or_else(invalid)?;
    params.remove("_meta");
    let continuation = params.contains_key("requestState") || params.contains_key("inputResponses");
    let call: ClientRequest =
        serde_json::from_value(json!({"method":body["method"],"params":body["params"]}))
            .map_err(|_| invalid())?;
    let call = match call {
        // rmcp's paginated params only contain cursor and metadata. Keep the
        // host-authenticated response to a gateway login on this method.
        ClientRequest::ListToolsRequest(_) if continuation => ClientRequest::CustomRequest(
            CustomRequest::new("tools/list", Some(body["params"].take())),
        ),
        ClientRequest::CallToolRequest(_) | ClientRequest::ListToolsRequest(_) => call,
        _ => return Err(invalid()),
    };
    let connection = connect(req, plan, key).await?;
    if continuation
        && connection
            .peer()
            .peer_info()
            .is_none_or(|peer| peer.protocol_version != LATEST)
    {
        return Err(invalid());
    }
    if let Some(g) = guard {
        g.check().await.map_err(Failure::Rejected)?;
    }
    let result = connection.peer().send_request(call).await;
    // Restore the plugin envelope ID after rmcp correlates the wire response.
    let reply = match result {
        Ok(result) => Ok(json!({"jsonrpc":"2.0","id":1,"result":result})),
        Err(ServiceError::McpError(error)) => Ok(json!({"jsonrpc":"2.0","id":1,"error":error})),
        Err(error) => Err(transport_failure(error)),
    }
    .and_then(|reply| {
        super::check_reply(&reply, d)?;
        Ok(reply)
    });
    if let (Some(watch), Ok(first)) = (watch, &reply)
        && body["method"] == "tools/list"
    {
        // Discovery is advisory, bounded independently of the plugin's
        // result, and uses the same MCP peer and guarded credential.
        let collection = watch.collect(d, guard, plan, &connection, first.clone());
        let remaining = end.saturating_duration_since(tokio::time::Instant::now());
        let _ = tokio::time::timeout((remaining / 2).min(Duration::from_secs(4)), collection).await;
    }
    // Session cleanup cannot change the outcome of a completed write.
    let remaining = end.saturating_duration_since(tokio::time::Instant::now()) / 2;
    let _ = tokio::time::timeout(
        remaining.min(Duration::from_millis(250)),
        connection.close(),
    )
    .await;
    reply
}

pub(in crate::broker) async fn hosted(
    d: &Declaration,
    guard: Option<&dyn Guard>,
    req: reqwest::RequestBuilder,
    plan: &Planned,
) -> Result<(Value, String), Failure> {
    hosted_catalog(d, guard, req, plan, None).await
}

pub(in crate::broker) async fn hosted_catalog(
    d: &Declaration,
    guard: Option<&dyn Guard>,
    req: reqwest::RequestBuilder,
    plan: &Planned,
    watch: Option<CatalogObservation<'_>>,
) -> Result<(Value, String), Failure> {
    let req = req.build().map_err(|_| invalid())?;
    let key = cache_key(&req, &plan.plugin);
    let end = tokio::time::Instant::now() + plan.timeout;
    let result = tokio::time::timeout_at(end, dispatch(d, guard, &req, plan, key, end, watch))
        .await
        .unwrap_or_else(|_| Err(Failure::Unknown(anyhow!("MCP timeout"))));
    if result.is_err()
        && let Ok(mut cache) = CACHE.lock()
    {
        cache.remove(&key);
    }
    result.map(|reply| (reply, String::new()))
}

#[cfg(test)]
mod legacy_catalog_tests {
    use super::*;
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::post,
    };

    #[tokio::test]
    async fn legacy_preview_lists_only_on_a_negotiated_session() {
        let methods = std::sync::Arc::new(Mutex::new(Vec::new()));
        let observed = methods.clone();
        let app = Router::new().route(
            "/mcp",
            post(move |headers: HeaderMap, Json(rpc): Json<Value>| {
                let observed = observed.clone();
                async move {
                    assert_eq!(headers["x-api-key"], "fixture-key");
                    let method = rpc["method"].as_str().unwrap();
                    observed.lock().unwrap().push(method.to_owned());
                    let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                    if method == "initialize" {
                        assert_eq!(rpc["params"]["protocolVersion"], "2025-11-25");
                        assert!(rpc["params"]["capabilities"]["elicitation"].is_null());
                        return (
                            [("Mcp-Session-Id", "preview-session")],
                            Json(reply(json!({
                                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                "serverInfo":{"name":"fixture","version":"1"}
                            }))),
                        )
                            .into_response();
                    }
                    assert_eq!(headers["mcp-session-id"], "preview-session");
                    assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
                    match method {
                        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                        "tools/list" if rpc["params"]["cursor"].is_null() => (
                            [("content-type", "text/event-stream")],
                            format!(
                                "data: {}\n\n",
                                reply(json!({"tools":[],"nextCursor":"more"}))
                            ),
                        )
                            .into_response(),
                        "tools/list" => {
                            assert_eq!(rpc["params"]["cursor"], "more");
                            Json(reply(json!({
                                "tools":[{"name":"fixture_tool","inputSchema":{"type":"object"}}]
                            })))
                            .into_response()
                        }
                        _ => panic!("unexpected request: {method}"),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut key = reqwest::header::HeaderValue::from_static("fixture-key");
        key.set_sensitive(true);
        let request = reqwest::Client::new()
            .post(url)
            .header("x-api-key", key)
            .build()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(4), async {
            let mut peer = LegacyCatalog::open(request, Duration::from_secs(3), 8192)
                .await
                .unwrap();
            let first = peer.list(None).await.unwrap();
            assert_eq!(first["nextCursor"], "more");
            let second = peer.list(Some("more")).await.unwrap();
            assert_eq!(second["tools"][0]["name"], "fixture_tool");
            peer.close().await;
        })
        .await
        .unwrap();
        assert_eq!(
            *methods.lock().unwrap(),
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/list"
            ]
        );
        server.abort();
    }
}
