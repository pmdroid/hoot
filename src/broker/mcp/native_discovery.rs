//! Native MCP metadata review and separately authorized, guarded calls.
//! Discovery cannot call tools. Runtime sends one exact approved read, or one
//! exact approved write whose outcome is classified once the frame is sent.
use super::{
    catalog_review::{self, MAX_CATALOG_BYTES, PageSource, Tool},
    hosted::{HootClient, LATEST, PREVIOUS},
    native_draft::PinnedTarget,
    native_policy::{NativePolicy, ReadFailure, ReadPolicy},
    routing,
    skill_review::MAX_RESPONSE,
};
use crate::{agent::plugin::valid_native_tool_args, broker::Guard};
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
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use url::Url;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ARGUMENTS: usize = 16 * 1024;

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
            target.transport_with(credentials.clone(), TIMEOUT, |http| GuardedHttp {
                http,
                endpoint: endpoint.clone(),
                guard: guard.clone(),
                read: None,
            })?;
        let tools = list_on(transport, endpoint, &credentials, guard.as_ref()).await?;
        let fingerprint = fingerprint(&tools, id, revision, endpoint)?;
        check(guard.as_ref(), endpoint).await?;
        Ok(CatalogPreview { tools, fingerprint })
    })
    .await
    .context("MCP discovery timed out")?
}

fn fingerprint(tools: &[Tool], id: Uuid, revision: i64, endpoint: &Url) -> Result<String> {
    catalog_review::fingerprint(
        tools,
        &json!({"native_connection":id,"revision":revision,"endpoint":endpoint.as_str()}),
    )
}

/// The server no longer lists the tool as the saved list has it. Nothing was
/// called, and the list is due for a refresh.
#[derive(Debug)]
pub(crate) struct ToolChanged;

impl std::fmt::Display for ToolChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP tool changed")
    }
}

impl std::error::Error for ToolChanged {}

/// Supplied only by the host after opening the connection's current, sealed
/// tool list. An external request or model output must never construct it.
pub(crate) struct NativeReadApproval<'a> {
    pub(crate) tool: &'a Tool,
    pub(crate) read_only: bool,
    /// Sealed with the same list; empty without a policy.
    pub(crate) policy: &'a NativePolicy,
}

/// A runtime guard must check the run lease, workspace and channel/read
/// grant, credential revision, and exact URL policy.
pub(crate) async fn invoke_read(
    approval: NativeReadApproval<'_>,
    target: &PinnedTarget,
    credentials: HeaderMap,
    guard: Arc<dyn Guard>,
    arguments: Value,
) -> Result<Value> {
    let endpoint = target.endpoint();
    let frame = prepare_read(&approval, arguments)?;
    tokio::time::timeout(TIMEOUT, async {
        check(guard.as_ref(), endpoint).await?;
        let transport =
            target.transport_with(credentials.clone(), TIMEOUT, |http| GuardedHttp {
                http,
                endpoint: endpoint.clone(),
                guard: guard.clone(),
                read: Some(frame.clone()),
            })?;
        invoke_on(
            transport,
            endpoint,
            &credentials,
            guard.as_ref(),
            approval,
            frame,
        )
        .await
    })
    .await
    .context("MCP read timed out")?
}

/// How one approved write ended. Only `Succeeded` and `Failed` are
/// definitive: a write whose frame may have reached the server and then
/// timed out, broke off or returned no complete answer is `Uncertain` and
/// is never retried.
#[derive(Debug)]
pub(crate) enum WriteOutcome {
    /// The server completed the call. `None` when its answer cannot be
    /// released, for example because it reflected a credential.
    Succeeded(Option<Value>),
    /// Nothing was sent, or the server reported a tool error. `outdated`
    /// when the server changed the tool since the list was saved.
    Failed {
        outdated: bool,
    },
    Uncertain,
}

impl WriteOutcome {
    pub(crate) const FAILED: Self = Self::Failed { outdated: false };
}

/// The exact frame of one approved write. The caller builds it before any
/// network I/O, so it can tell afterwards whether the frame left Hoot.
pub(crate) fn prepare_write(
    approval: &NativeReadApproval<'_>,
    arguments: Value,
) -> Result<Arc<ReadFrame>> {
    ensure!(
        !approval.read_only
            && super::tool_name(&approval.tool.name)
            && arguments.is_object()
            && serde_json::to_vec(&arguments)?.len() <= MAX_ARGUMENTS,
        "MCP write is not an approved bounded invocation"
    );
    ensure!(
        valid_native_tool_args(&approval.tool.input_schema, &arguments),
        "MCP arguments do not satisfy the reviewed input schema"
    );
    let policy = approval.policy.for_write(&approval.tool.name);
    policy.check_arguments(&arguments)?;
    Ok(Arc::new(ReadFrame {
        name: approval.tool.name.clone(),
        routing: routing::headers(&approval.tool.input_schema, &arguments)?,
        arguments,
        policy,
        state: AtomicU8::new(0),
        failure: Default::default(),
    }))
}

/// Sends one approved write on a fresh peer after that same peer
/// lists the tool unchanged. The guard is the same as a read's.
pub(crate) async fn invoke_write(
    approval: NativeReadApproval<'_>,
    target: &PinnedTarget,
    credentials: HeaderMap,
    guard: Arc<dyn Guard>,
    frame: Arc<ReadFrame>,
) -> WriteOutcome {
    let endpoint = target.endpoint();
    let transport = match target.transport_with(credentials.clone(), TIMEOUT, {
        let (endpoint, guard, frame) = (endpoint.clone(), guard.clone(), frame.clone());
        move |http| GuardedHttp {
            http,
            endpoint,
            guard,
            read: Some(frame),
        }
    }) {
        Ok(transport) => transport,
        Err(_) => return WriteOutcome::FAILED,
    };
    write_on(
        transport,
        endpoint,
        &credentials,
        guard.as_ref(),
        approval,
        frame,
    )
    .await
}

async fn write_on(
    transport: StreamableHttpClientTransport<GuardedHttp>,
    endpoint: &Url,
    credentials: &HeaderMap,
    guard: &dyn Guard,
    approval: NativeReadApproval<'_>,
    frame: Arc<ReadFrame>,
) -> WriteOutcome {
    let sent = frame.clone();
    let outcome = tokio::time::timeout(TIMEOUT, async {
        let peer = connect(transport, endpoint, credentials, guard).await?;
        let outcome = async {
            let tools = list_peer(&peer, endpoint, credentials, guard).await?;
            ensure!(tools.iter().any(|tool| tool == approval.tool), ToolChanged);
            check(guard, endpoint).await?;
            let request = serde_json::from_value::<ClientRequest>(json!({
                "method":"tools/call",
                "params":{"name":frame.name,"arguments":frame.arguments},
            }))?;
            ensure!(
                matches!(request, ClientRequest::CallToolRequest(_)),
                "invalid approved MCP write"
            );
            frame.arm()?;
            // From here the server may have acted. Errors are classified by
            // whether the frame left Hoot, never retried.
            let Ok(ServerResult::CallToolResult(result)) = peer.peer().send_request(request).await
            else {
                return Ok(WriteOutcome::Uncertain);
            };
            let Ok(payload) = serde_json::to_value(result) else {
                return Ok(WriteOutcome::Uncertain);
            };
            if !(payload["resultType"].is_null() || payload["resultType"] == "complete") {
                return Ok(WriteOutcome::Uncertain);
            }
            if !(payload["isError"].is_null() || payload["isError"] == false) {
                return Ok(WriteOutcome::FAILED);
            }
            // The write happened. A revoked grant or an unreleasable answer
            // only withholds the result.
            let released = (check(guard, endpoint).await.is_ok()
                && !contains_credential(&payload, credentials))
            .then(|| frame.policy.release(&payload).ok())
            .flatten();
            Ok(WriteOutcome::Succeeded(released))
        }
        .await;
        let _ = tokio::time::timeout(Duration::from_millis(250), peer.close()).await;
        outcome
    })
    .await;
    match outcome {
        Ok(Ok(outcome)) => outcome,
        // Before the frame was handed to the transport nothing was sent.
        _ if sent.sent() => WriteOutcome::Uncertain,
        Ok(Err(error)) if error.is::<ToolChanged>() => WriteOutcome::Failed { outdated: true },
        _ => WriteOutcome::FAILED,
    }
}

fn prepare_read(approval: &NativeReadApproval<'_>, arguments: Value) -> Result<Arc<ReadFrame>> {
    ensure!(
        approval.read_only
            && super::tool_name(&approval.tool.name)
            && arguments.is_object()
            && serde_json::to_vec(&arguments)?.len() <= MAX_ARGUMENTS,
        "MCP read is not an approved bounded invocation"
    );
    ensure!(
        valid_native_tool_args(&approval.tool.input_schema, &arguments),
        "MCP arguments do not satisfy the reviewed input schema"
    );
    let policy = approval.policy.for_tool(&approval.tool.name);
    policy.check_arguments(&arguments)?;
    Ok(Arc::new(ReadFrame {
        name: approval.tool.name.clone(),
        routing: routing::headers(&approval.tool.input_schema, &arguments)?,
        arguments,
        policy,
        state: AtomicU8::new(0),
        failure: Default::default(),
    }))
}

async fn invoke_on(
    transport: StreamableHttpClientTransport<GuardedHttp>,
    endpoint: &Url,
    credentials: &HeaderMap,
    guard: &dyn Guard,
    approval: NativeReadApproval<'_>,
    frame: Arc<ReadFrame>,
) -> Result<Value> {
    let classify = |error: anyhow::Error| {
        if let Some(failure) = frame.failure.get() {
            return error.context(*failure);
        }
        error
    };
    let peer = connect(transport, endpoint, credentials, guard)
        .await
        .map_err(classify)?;
    let result = async {
        let tools = list_peer(&peer, endpoint, credentials, guard)
            .await
            .map_err(classify)?;
        ensure!(tools.iter().any(|tool| tool == approval.tool), ToolChanged);
        check(guard, endpoint).await?;
        let request = serde_json::from_value::<ClientRequest>(json!({
            "method":"tools/call",
            "params":{"name":frame.name,"arguments":frame.arguments},
        }))?;
        ensure!(
            matches!(request, ClientRequest::CallToolRequest(_)),
            "invalid approved MCP read"
        );
        frame.arm()?;
        let result = peer.peer().send_request(request).await.map_err(|error| {
            let fallback = if matches!(error, rmcp::service::ServiceError::McpError(_)) {
                ReadFailure::Tool
            } else {
                ReadFailure::Unavailable
            };
            frame.failure.get().copied().unwrap_or(fallback)
        })?;
        check(guard, endpoint).await?;
        let ServerResult::CallToolResult(result) = result else {
            anyhow::bail!("MCP read returned an unsupported result");
        };
        let payload = serde_json::to_value(result)?;
        ensure!(
            payload["resultType"].is_null() || payload["resultType"] == "complete",
            "MCP read did not complete"
        );
        ensure!(
            payload["isError"].is_null() || payload["isError"] == false,
            ReadFailure::Tool
        );
        // Check the raw payload before any shaping can hide an echo.
        ensure!(
            !contains_credential(&payload, credentials),
            "MCP read response cannot be released"
        );
        // Strip provider protocol metadata and non-text attachments, then
        // apply the sealed result policy. The released data stays untrusted.
        frame.policy.release(&payload)
    }
    .await;
    finish_peer(peer, endpoint, guard).await?;
    result
}

/// One approved read or write `tools/call` frame.
pub(crate) struct ReadFrame {
    name: String,
    arguments: Value,
    routing: Headers,
    policy: ReadPolicy,
    // 0: no live snapshot verified, 1: armed, 2: consumed at transport.
    state: AtomicU8,
    failure: std::sync::OnceLock<ReadFailure>,
}

impl ReadFrame {
    /// Whether the transport took the frame, so the server may have seen it.
    pub(crate) fn sent(&self) -> bool {
        self.state.load(Ordering::Acquire) == 2
    }

    fn arm(&self) -> Result<()> {
        ensure!(
            self.state
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "MCP read was already armed"
        );
        Ok(())
    }

    /// Fixed by the sealed policy, never by the model or the server.
    fn ceiling(&self) -> usize {
        self.policy.result.ceiling()
    }

    fn take(&self, call: &Value, headers: &Headers) -> bool {
        let standard = headers
            .get(&HeaderName::from_static("mcp-protocol-version"))
            .is_some_and(|value| value == LATEST.as_str());
        call["params"]["name"] == self.name
            && call["params"]["arguments"] == self.arguments
            && (!standard
                || self
                    .routing
                    .iter()
                    .all(|(name, value)| headers.get(name) == Some(value)))
            && headers.iter().all(|(name, value)| match name.as_str() {
                "mcp-method" => value == "tools/call",
                "mcp-name" => value == self.name.as_str(),
                "mcp-protocol-version" => value == LATEST.as_str() || value == PREVIOUS.as_str(),
                _ => standard && self.routing.get(name) == Some(value),
            })
            && self
                .state
                .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }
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
    let peer = connect(transport, endpoint, credentials, guard).await?;
    let items = list_peer(&peer, endpoint, credentials, guard).await;
    finish_peer(peer, endpoint, guard).await?;
    items
}

async fn connect(
    transport: StreamableHttpClientTransport<GuardedHttp>,
    endpoint: &Url,
    credentials: &HeaderMap,
    guard: &dyn Guard,
) -> Result<McpConnection> {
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
    Ok(McpConnection::new(peer))
}

async fn list_peer(
    peer: &McpConnection,
    endpoint: &Url,
    credentials: &HeaderMap,
    guard: &dyn Guard,
) -> Result<Vec<Tool>> {
    catalog_review::list_pages(&mut Pages {
        endpoint,
        credentials,
        guard,
        peer,
    })
    .await
}

async fn finish_peer(peer: McpConnection, endpoint: &Url, guard: &dyn Guard) -> Result<()> {
    // A denied or replaced revision must not send any further requests.
    check(guard, endpoint).await?;
    let _ = tokio::time::timeout(Duration::from_millis(250), peer.close()).await;
    check(guard, endpoint).await
}

// rmcp owns the lifecycle and can issue several network frames before it
// returns a peer. Check each HTTP frame, not just before initialize/list.
#[derive(Clone)]
struct GuardedHttp {
    http: mcp_http::Client,
    endpoint: Url,
    guard: Arc<dyn Guard>,
    read: Option<Arc<ReadFrame>>,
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
        let request = serde_json::to_value(&message)?;
        self.allowed(&uri, auth_header.as_deref()).await?;
        let ceiling = match request["method"].as_str() {
            Some("tools/list") => MAX_CATALOG_BYTES,
            Some("server/discover" | "initialize" | "notifications/initialized") => MAX_RESPONSE,
            Some("tools/call") => match self.read.as_ref() {
                Some(frame) if frame.take(&request, &custom_headers) => frame.ceiling(),
                _ => {
                    return Err(StreamableHttpError::UnexpectedServerResponse(
                        "not an approved catalog frame".into(),
                    ));
                }
            },
            _ => {
                return Err(StreamableHttpError::UnexpectedServerResponse(
                    "not an approved catalog frame".into(),
                ));
            }
        };
        limits.max_sse_event_size = limits.max_sse_event_size.min(ceiling);
        limits.max_json_response_size = limits.max_json_response_size.min(ceiling);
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
            .inspect_err(|err| {
                if let Some(frame) = &self.read {
                    let failure = match err {
                        StreamableHttpError::ResponseBodyTooLarge { .. } => ReadFailure::TooLarge,
                        StreamableHttpError::Client(err) if err.is_timeout() => {
                            ReadFailure::Timeout
                        }
                        StreamableHttpError::Client(err)
                            if err
                                .status()
                                .is_some_and(|s| matches!(s.as_u16(), 401 | 403)) =>
                        {
                            ReadFailure::Access
                        }
                        StreamableHttpError::HttpStatus(err) if matches!(err.status, 401 | 403) => {
                            ReadFailure::Access
                        }
                        _ => return,
                    };
                    let _ = frame.failure.set(failure);
                }
            })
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

/// Integration tests use a loopback transport without bypassing the live run,
/// audience, channel, credential or reviewed endpoint checks.
#[cfg(test)]
pub(crate) async fn invoke_fixture(
    approval: NativeReadApproval<'_>,
    reviewed: &Url,
    fixture: &str,
    credentials: HeaderMap,
    guard: Arc<dyn Guard>,
    arguments: Value,
) -> Result<Value> {
    let wire = Url::parse(fixture)?;
    ensure!(
        wire.scheme() == "http"
            && wire.host_str() == Some("127.0.0.1")
            && wire.username().is_empty()
            && wire.password().is_none()
            && wire.query().is_none()
            && wire.fragment().is_none(),
        "native MCP runtime fixture must use loopback"
    );
    struct DialFixture {
        reviewed: Url,
        wire: Url,
        live: Arc<dyn Guard>,
    }
    #[async_trait::async_trait]
    impl Guard for DialFixture {
        async fn check(&self) -> Result<()> {
            self.live.check().await
        }

        async fn check_target(&self, target: &Url) -> Result<()> {
            ensure!(*target == self.wire, "native MCP runtime fixture changed");
            self.live.check_target(&self.reviewed).await
        }
    }
    let frame = prepare_read(&approval, arguments)?;
    let guard = Arc::new(DialFixture {
        reviewed: reviewed.clone(),
        wire: wire.clone(),
        live: guard,
    });
    let transport = tests::test_transport_with(
        &wire,
        credentials.clone(),
        guard.clone(),
        Some(frame.clone()),
    );
    invoke_on(
        transport,
        &wire,
        &credentials,
        guard.as_ref(),
        approval,
        frame,
    )
    .await
}

/// The write counterpart of [`invoke_fixture`], for integration tests.
#[cfg(test)]
pub(crate) async fn invoke_write_fixture(
    approval: NativeReadApproval<'_>,
    reviewed: &Url,
    fixture: &str,
    credentials: HeaderMap,
    guard: Arc<dyn Guard>,
    frame: Arc<ReadFrame>,
) -> WriteOutcome {
    let Ok(wire) = Url::parse(fixture) else {
        return WriteOutcome::FAILED;
    };
    if !(wire.scheme() == "http" && wire.host_str() == Some("127.0.0.1")) {
        return WriteOutcome::FAILED;
    }
    struct DialFixture {
        reviewed: Url,
        wire: Url,
        live: Arc<dyn Guard>,
    }
    #[async_trait::async_trait]
    impl Guard for DialFixture {
        async fn check(&self) -> Result<()> {
            self.live.check().await
        }

        async fn check_target(&self, target: &Url) -> Result<()> {
            ensure!(*target == self.wire, "native MCP runtime fixture changed");
            self.live.check_target(&self.reviewed).await
        }
    }
    let guard = Arc::new(DialFixture {
        reviewed: reviewed.clone(),
        wire: wire.clone(),
        live: guard,
    });
    let transport = tests::test_transport_with(
        &wire,
        credentials.clone(),
        guard.clone(),
        Some(frame.clone()),
    );
    write_on(
        transport,
        &wire,
        &credentials,
        guard.as_ref(),
        approval,
        frame,
    )
    .await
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
        test_transport_with(endpoint, headers, guard, None)
    }

    pub(super) fn test_transport_with(
        endpoint: &Url,
        headers: HeaderMap,
        guard: Arc<dyn Guard>,
        read: Option<Arc<ReadFrame>>,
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
                read,
            },
            StreamableHttpClientTransportConfig::with_uri(endpoint.as_str())
                .max_json_response_size(MAX_CATALOG_BYTES)
                .max_sse_event_size(MAX_CATALOG_BYTES)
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
                                    "description":if echo {"reflected fixture-token-local".into()} else {"note ".repeat(MAX_RESPONSE / 2)}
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
                assert!(tools[0]["description"].as_str().unwrap().len() > 2 * MAX_RESPONSE);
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

    #[test]
    fn runtime_frame_is_exactly_once_and_cannot_add_mcp_argument_headers() {
        let frame = ReadFrame {
            name: "web_search_fixture".into(),
            arguments: json!({"query":"public docs"}),
            routing: Headers::new(),
            policy: ReadPolicy::default(),
            state: AtomicU8::new(0),
            failure: Default::default(),
        };
        let request =
            json!({"method":"tools/call","params":{"name":frame.name,"arguments":frame.arguments}});
        let mut headers = Headers::new();
        assert!(!frame.take(&request, &headers));
        frame.arm().unwrap();
        headers.insert(
            HeaderName::from_static("mcp-param-query"),
            HeaderValue::from_static("public docs"),
        );
        assert!(!frame.take(&request, &headers));
        headers.clear();
        assert!(!frame.take(
            &json!({"params":{"name":frame.name,"arguments":{"query":"other"}}}),
            &headers
        ));
        assert!(frame.take(&request, &headers));
        assert!(!frame.take(&request, &headers));
    }

    #[tokio::test]
    async fn native_read_mirrors_only_reviewed_arguments_into_routing_headers() {
        let app = Router::new().route("/mcp", any(|headers: Incoming, Json(request): Json<Value>| async move {
            let result = match request["method"].as_str().unwrap() {
                "server/discover" => json!({
                    "resultType":"complete","capabilities":{"tools":{}},
                    "ttlMs":1,"cacheScope":"private","acceptedVersion":"2026-07-28",
                    "supportedVersions":["2026-07-28"]
                }),
                "tools/list" => json!({"tools":[{
                    "name":"get_file_contents","description":"Read fixture files",
                    "annotations":{"readOnlyHint":true},
                    "inputSchema":{"type":"object","required":["owner","repo"],"additionalProperties":false,
                        "properties":{
                            "owner":{"type":"string","x-mcp-header":"owner"},
                            "repo":{"type":"string","x-mcp-header":"repo"},
                            "path":{"type":"string"}
                        }
                    }
                }]}),
                "tools/call" => {
                    assert_eq!(headers["mcp-param-owner"], "fixture");
                    assert_eq!(headers["mcp-param-repo"], "source");
                    assert!(!headers.contains_key("mcp-param-path"));
                    json!({"content":[{"type":"text","text":"fixture source"}]})
                }
                method => panic!("unexpected MCP method {method}"),
            };
            Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
        }));
        let (endpoint, server) = serve(app).await;
        let guard = Arc::new(Active(AtomicBool::new(true)));
        let headers = credentials();
        let tools = list_on(
            test_transport(&endpoint, headers.clone(), guard.clone()),
            &endpoint,
            &headers,
            guard.as_ref(),
        )
        .await
        .unwrap();
        let approval = NativeReadApproval {
            tool: &tools[0],
            read_only: true,
            policy: &NativePolicy::default(),
        };
        let frame = prepare_read(
            &approval,
            json!({"owner":"fixture","repo":"source","path":"README.md"}),
        )
        .unwrap();
        let response = invoke_on(
            test_transport_with(
                &endpoint,
                headers.clone(),
                guard.clone(),
                Some(frame.clone()),
            ),
            &endpoint,
            &headers,
            guard.as_ref(),
            approval,
            frame,
        )
        .await
        .unwrap();
        assert_eq!(response["text"], json!(["fixture source"]));
        server.abort();
    }

    #[test]
    fn runtime_frame_checks_routing_header_values_before_arming_the_send() {
        let name = HeaderName::from_static("mcp-param-repo");
        let frame = ReadFrame {
            name: "get_file_contents".into(),
            arguments: json!({"repo":"source"}),
            routing: Headers::from([(name.clone(), HeaderValue::from_static("source"))]),
            policy: ReadPolicy::default(),
            state: AtomicU8::new(0),
            failure: Default::default(),
        };
        frame.arm().unwrap();
        let request =
            json!({"method":"tools/call","params":{"name":frame.name,"arguments":frame.arguments}});
        let mut headers = Headers::from([(
            HeaderName::from_static("mcp-protocol-version"),
            HeaderValue::from_static("2026-07-28"),
        )]);
        assert!(!frame.take(&request, &headers));
        headers.insert(name.clone(), HeaderValue::from_static("different-repo"));
        assert!(!frame.take(&request, &headers));
        headers.insert(name, HeaderValue::from_static("source"));
        assert!(frame.take(&request, &headers));
        assert!(!frame.take(&request, &headers));
    }

    #[tokio::test]
    async fn native_read_rechecks_its_own_tool_on_one_peer_and_withholds_revoked_results() {
        for case in [
            "success",
            "hint only",
            "drift",
            "revoked while listing",
            "revoked while calling",
            "credential echo",
        ] {
            let allowed = Arc::new(Active(AtomicBool::new(true)));
            let calls = Arc::new(AtomicUsize::new(0));
            let sessions = Arc::new(AtomicUsize::new(0));
            let verified_peers = Arc::new(Mutex::new(Vec::<String>::new()));
            let query_schema = json!({
                "type":"object",
                "properties":{"query":{"type":"string"}},
                "required":["query"],
                "additionalProperties":false,
            });
            let schema = query_schema.clone();
            let (endpoint, server) = serve(Router::new().route("/mcp", any({
                let (allowed, calls, sessions, verified_peers) =
                    (allowed.clone(), calls.clone(), sessions.clone(), verified_peers.clone());
                move |method: Method, headers: Incoming, bytes: axum::body::Bytes| {
                    let (allowed, calls, sessions, verified_peers, schema) =
                        (allowed.clone(), calls.clone(), sessions.clone(), verified_peers.clone(), schema.clone());
                    async move {
                        if method != Method::POST {
                            return StatusCode::METHOD_NOT_ALLOWED.into_response();
                        }
                        assert_eq!(headers["x-api-key"], "synthetic-mcp-read-key");
                        let rpc: Value = serde_json::from_slice(&bytes).unwrap();
                        let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                        match rpc["method"].as_str().unwrap() {
                            "server/discover" => StatusCode::BAD_REQUEST.into_response(),
                            "initialize" => {
                                let session = format!("runtime-test-{}", sessions.fetch_add(1, Ordering::SeqCst));
                                (
                                    [("mcp-session-id", session)],
                                    Json(reply(json!({
                                        "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                        "serverInfo":{"name":"synthetic","version":"1"},
                                    }))),
                                ).into_response()
                            }
                            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                            "tools/list" => {
                                let session = headers["mcp-session-id"].to_str().unwrap().to_owned();
                                verified_peers.lock().unwrap().push(session.clone());
                                let runtime = session != "runtime-test-0";
                                if runtime && case == "revoked while listing" {
                                    allowed.0.store(false, Ordering::SeqCst);
                                }
                                Json(reply(json!({"tools":[
                                    {"name":"web_search_fixture","description":if runtime && case == "drift" {"changed"} else {"unchanged"},"inputSchema":schema,"annotations":{"readOnlyHint":true}},
                                    {"name":"catalog_companion","description":if runtime {"another tool may change"} else {"unchanged"},"inputSchema":{"type":"object"}},
                                ]}))).into_response()
                            }
                            "tools/call" => {
                                let session = headers["mcp-session-id"].to_str().unwrap();
                                assert_eq!(verified_peers.lock().unwrap().last().map(String::as_str), Some(session));
                                assert_eq!(rpc["params"]["name"], "web_search_fixture");
                                assert_eq!(rpc["params"]["arguments"], json!({"query":"public docs"}));
                                calls.fetch_add(1, Ordering::SeqCst);
                                if case == "revoked while calling" { allowed.0.store(false, Ordering::SeqCst); }
                                Json(reply(json!({
                                    "content":[{"type":"text","text":if case == "credential echo" {"synthetic-mcp-read-key"} else {"Synthetic public facts"}}],
                                    "_meta":{"opaque":"not-model-output"},
                                }))).into_response()
                            }
                            method => panic!("unapproved fixture operation {method}"),
                        }
                    }
                }
            }))).await;
            let mut headers = HeaderMap::new();
            let mut fixture = HeaderValue::from_static("synthetic-mcp-read-key");
            fixture.set_sensitive(true);
            headers.insert("x-api-key", fixture);
            let tools = list_on(
                test_transport(&endpoint, headers.clone(), allowed.clone()),
                &endpoint,
                &headers,
                allowed.as_ref(),
            )
            .await
            .unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            let approval = NativeReadApproval {
                tool: tools
                    .iter()
                    .find(|tool| tool.name == "web_search_fixture")
                    .unwrap(),
                read_only: case != "hint only",
                policy: &NativePolicy::default(),
            };
            let frame = prepare_read(&approval, json!({"query":"public docs"}));
            if case == "hint only" {
                assert!(frame.is_err());
                assert_eq!(sessions.load(Ordering::SeqCst), 1);
                server.abort();
                continue;
            }
            let frame = frame.unwrap();
            let transport = test_transport_with(
                &endpoint,
                headers.clone(),
                allowed.clone(),
                Some(frame.clone()),
            );
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                invoke_on(
                    transport,
                    &endpoint,
                    &headers,
                    allowed.as_ref(),
                    approval,
                    frame,
                ),
            )
            .await
            .unwrap();
            if case == "success" {
                assert_eq!(
                    result.unwrap(),
                    json!({"structured_content":null,"text":["Synthetic public facts"]})
                );
            } else {
                assert!(result.is_err(), "{case}");
            }
            assert_eq!(
                calls.load(Ordering::SeqCst),
                usize::from(matches!(
                    case,
                    "success" | "revoked while calling" | "credential echo"
                )),
                "{case}"
            );
            server.abort();
        }
    }
    /// One approved read against a synthetic peer. Returns the released
    /// value and how many `tools/call` frames reached the server.
    async fn policy_read(policy: Value, arguments: Value, result: Value) -> (Result<Value>, usize) {
        let allowed = Arc::new(Active(AtomicBool::new(true)));
        let calls = Arc::new(AtomicUsize::new(0));
        let schema = json!({
            "type":"object",
            "properties":{"owner":{"type":"string"},"repo":{"type":"string"},"path":{"type":"string"}},
            "additionalProperties":false,
        });
        let (endpoint, server) = serve(Router::new().route(
            "/mcp",
            any({
                let (calls, schema, result) = (calls.clone(), schema.clone(), result.clone());
                move |method: Method, bytes: axum::body::Bytes| {
                    let (calls, schema, result) = (calls.clone(), schema.clone(), result.clone());
                    async move {
                        if method != Method::POST {
                            return StatusCode::METHOD_NOT_ALLOWED.into_response();
                        }
                        let rpc: Value = serde_json::from_slice(&bytes).unwrap();
                        let reply =
                            |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                        match rpc["method"].as_str().unwrap() {
                            "server/discover" => StatusCode::BAD_REQUEST.into_response(),
                            "initialize" => Json(reply(json!({
                                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                "serverInfo":{"name":"synthetic","version":"1"},
                            })))
                            .into_response(),
                            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                            "tools/list" => Json(reply(json!({"tools":[
                                {"name":"get_file_contents","inputSchema":schema},
                            ]})))
                            .into_response(),
                            "tools/call" => {
                                calls.fetch_add(1, Ordering::SeqCst);
                                Json(reply(result)).into_response()
                            }
                            method => panic!("unapproved fixture operation {method}"),
                        }
                    }
                }
            }),
        ))
        .await;
        let headers = HeaderMap::new();
        let tools = list_on(
            test_transport(&endpoint, headers.clone(), allowed.clone()),
            &endpoint,
            &headers,
            allowed.as_ref(),
        )
        .await
        .unwrap();
        let policy: NativePolicy = serde_json::from_value(policy).unwrap();
        policy.validate(["get_file_contents"], []).unwrap();
        let approval = NativeReadApproval {
            tool: &tools[0],
            read_only: true,
            policy: &policy,
        };
        let released = match prepare_read(&approval, arguments) {
            Err(error) => Err(error),
            Ok(frame) => {
                let transport = test_transport_with(
                    &endpoint,
                    headers.clone(),
                    allowed.clone(),
                    Some(frame.clone()),
                );
                tokio::time::timeout(
                    Duration::from_secs(3),
                    invoke_on(
                        transport,
                        &endpoint,
                        &headers,
                        allowed.as_ref(),
                        approval,
                        frame,
                    ),
                )
                .await
                .unwrap()
            }
        };
        server.abort();
        (released, calls.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn native_read_policy_denies_arguments_before_any_call() {
        let pinned = json!({"tools":{
            "*":{"arguments":[
                {"pointer":"/owner","required":true,"one_of":["octo-org"]},
                {"pointer":"/repo","required":true,"one_of":["hoot"]}
            ]},
            "get_file_contents":{"arguments":[{"pointer":"/path","deny":[".env","*.pem",".git/*"]}]}
        }});
        let ok = json!({"content":[{"type":"text","text":"file body"}]});
        let (released, calls) = policy_read(
            pinned.clone(),
            json!({"owner":"octo-org","repo":"hoot","path":"src/main.rs"}),
            ok.clone(),
        )
        .await;
        assert_eq!(
            released.unwrap(),
            json!({"structured_content":null,"text":["file body"]})
        );
        assert_eq!(calls, 1);
        for arguments in [
            json!({"owner":"octo-org","repo":"hoot","path":"config/.env"}),
            json!({"owner":"octo-org","repo":"hoot","path":"certs/site.PEM"}),
            json!({"owner":"octo-org","repo":"hoot","path":".git/config"}),
            json!({"owner":"octo-org","repo":"hoot","path":"docs/../../outside"}),
            json!({"owner":"octo-org","repo":"hoot","path":"docs/%2e%2e/%2e%2e/outside"}),
            json!({"owner":"octo-org","repo":"other","path":"README.md"}),
            json!({"owner":"someone","repo":"hoot","path":"README.md"}),
            json!({"repo":"hoot","path":"README.md"}),
        ] {
            let (released, calls) =
                policy_read(pinned.clone(), arguments.clone(), ok.clone()).await;
            let error = released.unwrap_err().to_string();
            assert_eq!(
                error,
                "MCP arguments are not allowed by the connection policy"
            );
            assert!(!error.contains(".env") && !error.contains("pem"));
            assert_eq!(calls, 0, "{arguments}");
        }
    }

    #[tokio::test]
    async fn native_read_policy_windows_large_text_only_when_configured() {
        let (failed, calls) = policy_read(
            json!({}),
            json!({}),
            json!({"isError":true,"content":[{"type":"text","text":"private error"}]}),
        )
        .await;
        assert_eq!(
            failed.unwrap_err().downcast::<ReadFailure>().unwrap(),
            ReadFailure::Tool
        );
        assert_eq!(calls, 1);
        let large = json!({"content":[{"type":"text","text":"line\n".repeat(12_000)}]});
        let (released, calls) = policy_read(json!({}), json!({}), large.clone()).await;
        assert_eq!(
            released.unwrap_err().downcast::<ReadFailure>().unwrap(),
            ReadFailure::TooLarge
        );
        assert_eq!(calls, 1);
        let windowed = json!({"tools":{"get_file_contents":{"result":{"max_text_bytes":20000}}}});
        let (released, calls) = policy_read(windowed, json!({}), large).await;
        let released = released.unwrap();
        assert_eq!(calls, 1);
        let text = released["text"].as_array().unwrap();
        assert_eq!(text.len(), 2);
        assert!(text[0].as_str().unwrap().starts_with("line\nline\n"));
        assert!(
            text[1]
                .as_str()
                .unwrap()
                .starts_with("[Hoot shortened this result: ")
        );
        assert!(serde_json::to_vec(&released).unwrap().len() <= 32 * 1024);
        // A shaped frame still has a fixed transport ceiling.
        let huge = json!({"content":[{"type":"text","text":"x".repeat(300 * 1024)}]});
        let windowed = json!({"tools":{"*":{"result":{"max_text_bytes":20000}}}});
        let (released, calls) = policy_read(windowed, json!({}), huge).await;
        assert!(released.is_err());
        assert_eq!(calls, 1);
    }

    /// One approved write against a synthetic peer. Returns the outcome and
    /// how many `tools/call` frames reached the server.
    async fn fixture_write(case: &'static str, arguments: Value) -> (Option<WriteOutcome>, usize) {
        let allowed = Arc::new(Active(AtomicBool::new(true)));
        let calls = Arc::new(AtomicUsize::new(0));
        let listed = Arc::new(AtomicUsize::new(0));
        let (endpoint, server) = serve(Router::new().route(
            "/mcp",
            any({
                let (calls, listed) = (calls.clone(), listed.clone());
                move |method: Method, bytes: axum::body::Bytes| {
                    let (calls, listed) = (calls.clone(), listed.clone());
                    async move {
                        if method != Method::POST {
                            return StatusCode::METHOD_NOT_ALLOWED.into_response();
                        }
                        let rpc: Value = serde_json::from_slice(&bytes).unwrap();
                        let reply =
                            |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                        match rpc["method"].as_str().unwrap() {
                            "server/discover" => StatusCode::BAD_REQUEST.into_response(),
                            "initialize" => Json(reply(json!({
                                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                "serverInfo":{"name":"synthetic","version":"1"},
                            })))
                            .into_response(),
                            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                            "tools/list" => {
                                let drift = case == "drift" && listed.fetch_add(1, Ordering::SeqCst) > 0;
                                Json(reply(json!({"tools":[{
                                    "name":"create_fixture_note",
                                    "description":if drift {"changed"} else {"Create a synthetic note"},
                                    "inputSchema":{"type":"object","properties":{
                                        "title":{"type":"string"},"team":{"type":"string"}},
                                        "required":["title"],"additionalProperties":false},
                                }]})))
                                .into_response()
                            }
                            "tools/call" => {
                                calls.fetch_add(1, Ordering::SeqCst);
                                match case {
                                    "bad gateway" => StatusCode::BAD_GATEWAY.into_response(),
                                    "tool error" => Json(reply(json!({
                                        "content":[{"type":"text","text":"rejected"}],"isError":true,
                                    })))
                                    .into_response(),
                                    _ => Json(reply(json!({"content":[
                                        {"type":"text","text":"Synthetic note created"},
                                        {"type":"image","data":"AAAA","mimeType":"image/png"},
                                    ]})))
                                    .into_response(),
                                }
                            }
                            method => panic!("unapproved fixture operation {method}"),
                        }
                    }
                }
            }),
        ))
        .await;
        let headers = HeaderMap::new();
        let tools = list_on(
            test_transport(&endpoint, headers.clone(), allowed.clone()),
            &endpoint,
            &headers,
            allowed.as_ref(),
        )
        .await
        .unwrap();
        let policy: NativePolicy = serde_json::from_value(json!({"tools":{"create_fixture_note":{
            "arguments":[{"pointer":"/team","required":true,"one_of":["ENG"]}]
        }}}))
        .unwrap();
        policy.validate([], ["create_fixture_note"]).unwrap();
        let approval = NativeReadApproval {
            tool: &tools[0],
            read_only: case == "read approval",
            policy: &policy,
        };
        let outcome = match prepare_write(&approval, arguments) {
            Err(_) => None,
            Ok(frame) => {
                if case == "revoked" {
                    allowed.0.store(false, Ordering::SeqCst);
                }
                let transport = test_transport_with(
                    &endpoint,
                    headers.clone(),
                    allowed.clone(),
                    Some(frame.clone()),
                );
                Some(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        write_on(
                            transport,
                            &endpoint,
                            &headers,
                            allowed.as_ref(),
                            approval,
                            frame,
                        ),
                    )
                    .await
                    .unwrap(),
                )
            }
        };
        server.abort();
        (outcome, calls.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn native_write_runs_once_and_classifies_ambiguous_outcomes() {
        let ok = json!({"title":"Synthetic","team":"ENG"});
        let (outcome, calls) = fixture_write("success", ok.clone()).await;
        let Some(WriteOutcome::Succeeded(Some(released))) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(released["text"], json!(["Synthetic note created"]));
        assert!(!released.to_string().contains("AAAA"));
        assert_eq!(calls, 1);
        // A tool error is a clear failure; a broken answer may have acted.
        let (outcome, calls) = fixture_write("tool error", ok.clone()).await;
        assert!(
            matches!(outcome, Some(WriteOutcome::Failed { .. })),
            "{outcome:?}"
        );
        assert_eq!(calls, 1);
        let (outcome, calls) = fixture_write("bad gateway", ok.clone()).await;
        assert!(
            matches!(outcome, Some(WriteOutcome::Uncertain)),
            "{outcome:?}"
        );
        assert_eq!(calls, 1, "an uncertain write is never retried");
        // A changed tool or a revoked grant stops before the write frame.
        for case in ["drift", "revoked"] {
            let (outcome, calls) = fixture_write(case, ok.clone()).await;
            assert!(
                matches!(outcome, Some(WriteOutcome::Failed { .. })),
                "{case}: {outcome:?}"
            );
            assert_eq!(calls, 0, "{case}");
            assert_eq!(
                matches!(outcome, Some(WriteOutcome::Failed { outdated: true })),
                case == "drift"
            );
        }
        // Policy, schema and read-only approvals refuse before any network call.
        for (case, arguments) in [
            ("policy", json!({"title":"Synthetic","team":"OPS"})),
            ("policy", json!({"title":"Synthetic"})),
            (
                "schema",
                json!({"title":"Synthetic","team":"ENG","extra":true}),
            ),
            ("read approval", ok.clone()),
        ] {
            let (outcome, calls) = fixture_write(case, arguments).await;
            assert!(outcome.is_none(), "{case}: {outcome:?}");
            assert_eq!(calls, 0, "{case}");
        }
    }

    #[tokio::test]
    async fn native_read_policy_drops_fields_and_rejects_binary() {
        let logs = json!({
            "structuredContent":{"logs":[{"id":"a","message":"private body","service":"web"}]},
            "content":[{"type":"text","text":"{\"logs\":[{\"id\":\"a\",\"message\":\"private body\"}]}"}],
        });
        let drop = json!({"tools":{"*":{"result":{"drop":["/logs/*/message"]}}}});
        let (released, _) = policy_read(drop, json!({}), logs).await;
        assert_eq!(
            released.unwrap(),
            json!({"structured_content":{"logs":[{"id":"a","service":"web"}]},"text":["{\"logs\":[{\"id\":\"a\"}]}"]})
        );
        let binary = json!({"content":[{"type":"text","text":"\u{89}PNG\r\n\u{1a}\n\u{0}\u{0}"}]});
        let reject = json!({"tools":{"get_file_contents":{"result":{"reject_binary":true}}}});
        let (released, calls) = policy_read(reject, json!({}), binary.clone()).await;
        assert_eq!(
            released.unwrap_err().to_string(),
            "MCP read returned binary or control characters"
        );
        assert_eq!(calls, 1);
        // Without the rule the existing release is unchanged.
        let (released, _) = policy_read(json!({}), json!({}), binary).await;
        assert!(released.is_ok());
    }
}
