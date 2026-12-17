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
        .timeout(plan.timeout)
        .build()
        .map_err(|_| invalid())?;
    let config = StreamableHttpClientTransportConfig::with_uri(request.url().as_str())
        .max_json_response_size(plan.max_bytes)
        .max_sse_event_size(plan.max_bytes)
        .max_error_response_size(0)
        .reinit_on_expired_session(false);
    let transport = StreamableHttpClientTransport::with_client(client, config);
    let mut info = rig_rmcp::client_config("Hoot", env!("CARGO_PKG_VERSION"));
    info.capabilities.elicitation =
        Some(ElicitationCapability::new().with_url(UrlElicitationCapability::new()));
    info.protocol_version = PREVIOUS;
    let info = HootClient(info);
    let cached = if plan.mcp.as_deref() == Some(super::SDK_VERSION) {
        Some(LATEST)
    } else {
        CACHE.lock().ok().and_then(|cache| {
            cache
                .get(&key)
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

async fn dispatch(
    d: &Declaration,
    guard: Option<&dyn Guard>,
    req: &reqwest::Request,
    plan: &Planned,
    key: Key,
    end: tokio::time::Instant,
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
    // Send one page or one approved call. Hoot must see input_required before
    // any continuation, so do not drive follow-up rounds automatically.
    let result = connection.peer().send_request(call).await;
    // Session cleanup cannot change the outcome of a completed write.
    let remaining = end.saturating_duration_since(tokio::time::Instant::now()) / 2;
    let _ = tokio::time::timeout(
        remaining.min(Duration::from_millis(250)),
        connection.close(),
    )
    .await;
    // Restore the plugin envelope ID after rmcp correlates the wire response.
    let reply = match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":1,"result":result}),
        Err(ServiceError::McpError(error)) => json!({"jsonrpc":"2.0","id":1,"error":error}),
        Err(error) => return Err(transport_failure(error)),
    };
    super::check_reply(&reply, d)?;
    Ok(reply)
}

pub(in crate::broker) async fn hosted(
    d: &Declaration,
    guard: Option<&dyn Guard>,
    req: reqwest::RequestBuilder,
    plan: &Planned,
) -> Result<(Value, String), Failure> {
    let req = req.build().map_err(|_| invalid())?;
    let key = cache_key(&req, &plan.plugin);
    let end = tokio::time::Instant::now() + plan.timeout;
    let result = tokio::time::timeout_at(end, dispatch(d, guard, &req, plan, key, end))
        .await
        .unwrap_or_else(|_| Err(Failure::Unknown(anyhow!("MCP timeout"))));
    if result.is_err()
        && let Ok(mut cache) = CACHE.lock()
    {
        cache.remove(&key);
    }
    result.map(|reply| (reply, String::new()))
}
