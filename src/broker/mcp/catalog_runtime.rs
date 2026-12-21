//! Read-only MCP invocation boundary. All inputs here are host-owned except
//! the tool name and arguments. The channel gate is implemented separately.
use super::catalog_review::{self, Tool};
use super::skill_host;
use super::skill_review::{ApprovedTransport, MAX_RESPONSE, Request};
use crate::{App, agent::plugin::schema::Shape, broker::Guard};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

const READ_ID: u32 = 18; // greater than discovery and all catalog page ids
const MAX_ARGUMENTS: usize = 16 * 1024;

/// Produced by an explicit, live catalog opt-in check. A regular plugin
/// grant is not a catalog grant. The implementation must also check live
/// workspace origin policy and role on every use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scope {
    pub workspace: String,
    pub generation: i64,
    pub channel: String,
    pub opt_in: Uuid,
    pub plugin: String,
    pub connection: String,
    pub approval: Uuid,
    pub fingerprint: String,
    pub endpoint: String,
}

#[async_trait]
pub(crate) trait ChannelAccess: Send + Sync {
    /// Return the currently allowed *read catalog* scope for this exact
    /// channel and plugin. Missing or revoked opt-in must return None.
    async fn current(&self, expected: &Scope) -> Result<Option<Scope>>;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    endpoint: String,
    fingerprint: String,
    tools: Vec<Reviewed>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reviewed {
    tool: Tool,
    access: Access,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Access {
    Read,
    Write,
}

/// This proof is single-use and created only after the live schema and the
/// arguments have passed the boundary. It cannot be built by a planner.
pub(super) struct ReadCall {
    name: String,
    arguments: Value,
}

impl ReadCall {
    pub(super) fn body(&self, id: u32) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":self.name,"arguments":self.arguments,"_meta":{
                "io.modelcontextprotocol/protocolVersion":super::SDK_VERSION,
                "io.modelcontextprotocol/clientInfo":{"name":"Hoot","version":env!("CARGO_PKG_VERSION")},
                "io.modelcontextprotocol/clientCapabilities":{}
            }}
        })
    }
}

#[async_trait]
trait Connection: ApprovedTransport {
    fn endpoint(&self) -> &str;
    /// Only the existing broker transport may implement this in production.
    async fn send_read(&mut self, read: &ReadCall, id: u32) -> Result<Vec<u8>>;
}

#[async_trait]
impl Connection for skill_host::Client {
    fn endpoint(&self) -> &str {
        self.endpoint()
    }

    async fn send_read(&mut self, read: &ReadCall, id: u32) -> Result<Vec<u8>> {
        self.send_catalog_read(read, id).await
    }
}

async fn current(access: &impl ChannelAccess, scope: &Scope) -> Result<()> {
    ensure!(
        access.current(scope).await?.as_ref() == Some(scope),
        "MCP catalog channel opt-in or approval is unavailable"
    );
    Ok(())
}

struct LiveList<'a, C, A> {
    connection: &'a mut C,
    access: &'a A,
    scope: &'a Scope,
}

#[async_trait]
impl<C: Connection, A: ChannelAccess> ApprovedTransport for LiveList<'_, C, A> {
    async fn send(&mut self, request: Request<'_>, id: u32) -> Result<Vec<u8>> {
        current(self.access, self.scope).await?;
        self.connection.send(request, id).await
    }
}

struct Host<A> {
    app: App,
    scope: Scope,
    access: Arc<A>,
}

async fn load_approval(app: &App, s: &Scope) -> Result<(String, Vec<u8>)> {
    sqlx::query_as(
        "SELECT key_id,snapshot FROM mcp_tool_catalog_approvals_current()
             WHERE id=$1 AND team_id=$2 AND generation=$3 AND plugin_id=$4
             AND connection_id=$5 AND fingerprint=$6 AND endpoint=$7",
    )
    .bind(s.approval)
    .bind(&s.workspace)
    .bind(s.generation)
    .bind(&s.plugin)
    .bind(&s.connection)
    .bind(&s.fingerprint)
    .bind(&s.endpoint)
    .fetch_optional(&app.db)
    .await?
    .context("MCP catalog approval is no longer current")
}

#[async_trait]
impl<A: ChannelAccess> ChannelAccess for Host<A> {
    async fn current(&self, expected: &Scope) -> Result<Option<Scope>> {
        if expected != &self.scope
            || self.access.current(expected).await?.as_ref() != Some(expected)
        {
            return Ok(None);
        }
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current()
             WHERE id=$1 AND team_id=$2 AND generation=$3 AND plugin_id=$4
             AND connection_id=$5 AND fingerprint=$6 AND endpoint=$7)",
        )
        .bind(expected.approval)
        .bind(&expected.workspace)
        .bind(expected.generation)
        .bind(&expected.plugin)
        .bind(&expected.connection)
        .bind(&expected.fingerprint)
        .bind(&expected.endpoint)
        .fetch_one(&self.app.db)
        .await?;
        Ok(live.then(|| expected.clone()))
    }
}

pub(super) async fn descriptors(
    app: &App,
    access: &impl ChannelAccess,
    scope: &Scope,
) -> Result<Vec<Tool>> {
    current(access, scope).await?;
    let (key, sealed) = load_approval(app, scope).await?;
    let opened = crate::visuals::open(
        &app.config,
        &key,
        scope.approval,
        "external_mcp_tools/v1",
        &sealed,
    )?;
    let snapshot: Snapshot = serde_json::from_slice(&opened)?;
    ensure!(
        snapshot.endpoint == scope.endpoint && snapshot.fingerprint == scope.fingerprint,
        "MCP approval changed"
    );
    current(access, scope).await?;
    Ok(snapshot
        .tools
        .into_iter()
        .filter(|t| t.access == Access::Read && Shape::compile(&t.tool.input_schema).is_ok())
        .map(|t| t.tool)
        .collect())
}

struct ScopedBroker<A>(Arc<Host<A>>);

#[async_trait]
impl<A: ChannelAccess> Guard for ScopedBroker<A> {
    async fn check(&self) -> Result<()> {
        current(self.0.as_ref(), &self.0.scope).await
    }

    async fn check_target(&self, url: &url::Url) -> Result<()> {
        ensure!(
            url.as_str() == self.0.scope.endpoint,
            "MCP approval endpoint mismatch"
        );
        self.check().await
    }
}

/// The host identifies a live run/channel via the explicit opt-in provider.
/// This boundary loads its own encrypted approval and guarded broker. Its
/// result is untrusted provider data, not already model-safe content.
pub(crate) async fn invoke(
    app: &App,
    access: Arc<impl ChannelAccess + 'static>,
    scope: &Scope,
    name: &str,
    arguments: Value,
) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(10), async {
        ensure!(
            scope.workspace == app.config.team_id && scope.generation == app.config.generation,
            "MCP approval workspace mismatch"
        );
        let host = Arc::new(Host {
            app: app.clone(),
            scope: scope.clone(),
            access,
        });
        current(host.as_ref(), scope).await?;
        let (key, sealed) = load_approval(app, scope).await?;
        let approved = crate::visuals::open(
            &app.config,
            &key,
            scope.approval,
            "external_mcp_tools/v1",
            &sealed,
        )?;
        let installed = crate::registry::load(app, None).await?;
        let plugin = installed
            .installed
            .get(&scope.plugin)
            .context("MCP plugin no longer installed")?;
        let broker = plugin
            .broker(app, &scope.plugin, None)
            .guarded(ScopedBroker(host.clone()));
        #[cfg(test)]
        let broker = match &app.setup.endpoint {
            Some(endpoint) => broker.with_rewrite(endpoint),
            None => broker,
        };
        let mut connection = skill_host::Client::new(broker, scope.plugin.clone()).await?;
        invoke_on(
            &mut connection,
            host.as_ref(),
            scope,
            &approved,
            name,
            arguments,
        )
        .await
    })
    .await
    .context("MCP catalog host timed out")?
}

async fn invoke_on(
    connection: &mut impl Connection,
    access: &impl ChannelAccess,
    scope: &Scope,
    approved_bytes: &[u8],
    name: &str,
    arguments: Value,
) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(10), async {
        current(access, scope).await?;
        ensure!(scope.connection == "shared", "unsupported MCP connection");
        ensure!(
            approved_bytes.len() <= 550_000,
            "MCP approval exceeds budget"
        );
        let snapshot: Snapshot = serde_json::from_slice(approved_bytes)?;
        ensure!(
            snapshot.endpoint == scope.endpoint
                && snapshot.fingerprint == scope.fingerprint
                && connection.endpoint() == scope.endpoint,
            "MCP approved connection changed"
        );
        let mut candidates = snapshot.tools.iter().filter(|r| r.tool.name == name);
        let selected = candidates.next().context("MCP tool was not approved")?;
        ensure!(
            selected.access == Access::Read && candidates.next().is_none(),
            "MCP tool is not an approved read"
        );
        ensure!(
            serde_json::to_vec(&arguments)?.len() <= MAX_ARGUMENTS,
            "MCP arguments exceed budget"
        );
        let shape = Shape::compile(&selected.tool.input_schema)?;
        ensure!(
            shape.check(&arguments),
            "arguments do not satisfy the reviewed MCP schema"
        );
        let listed = catalog_review::list_on(&mut LiveList {
            connection,
            access,
            scope,
        })
        .await?;
        ensure!(
            listed.iter().any(|tool| tool == &selected.tool),
            "MCP tool or schema changed"
        );
        current(access, scope).await?;
        let read = ReadCall {
            name: name.into(),
            arguments,
        };
        let bytes = connection.send_read(&read, READ_ID).await?;
        current(access, scope).await?;
        reply(&bytes)
    })
    .await
    .context("MCP catalog read timed out")?
}

fn reply(bytes: &[u8]) -> Result<Value> {
    ensure!(bytes.len() <= MAX_RESPONSE, "MCP result exceeds budget");
    let response: Value = serde_json::from_slice(bytes)?;
    let result = &response["result"];
    ensure!(
        response["jsonrpc"] == "2.0"
            && response["id"] == READ_ID
            && response.get("error").is_none()
            && result["resultType"] == "complete"
            && result
                .get("isError")
                .is_none_or(|error| error.as_bool() == Some(false))
            && result.get("requestState").is_none()
            && result.get("inputRequests").is_none(),
        "MCP catalog read did not complete"
    );
    Ok(result.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    const ENDPOINT: &str = "https://example.test/mcp";

    struct Gate(Arc<AtomicBool>, Scope);

    #[async_trait]
    impl ChannelAccess for Gate {
        async fn current(&self, _: &Scope) -> Result<Option<Scope>> {
            Ok(self.0.load(Ordering::Relaxed).then(|| self.1.clone()))
        }
    }

    struct Fixture {
        endpoint: String,
        live_schema: Value,
        result: Value,
        reads: Vec<Value>,
        listed: usize,
        revoke_on_list: Option<Arc<AtomicBool>>,
        revoke_on_read: Option<Arc<AtomicBool>>,
    }

    #[async_trait]
    impl ApprovedTransport for Fixture {
        async fn send(&mut self, request: Request<'_>, id: u32) -> Result<Vec<u8>> {
            let mut result = match request {
                Request::Discover => {
                    json!({"capabilities":{"tools":{}},"supportedVersions":[super::super::SDK_VERSION]})
                }
                Request::ToolList(None) => {
                    self.listed += 1;
                    if let Some(revoke) = &self.revoke_on_list {
                        revoke.store(false, Ordering::Relaxed);
                    }
                    json!({"tools":[{"name":"query","inputSchema":self.live_schema}]})
                }
                _ => panic!("unexpected request"),
            };
            result["resultType"] = json!("complete");
            result["ttlMs"] = json!(1000);
            result["cacheScope"] = json!("private");
            Ok(serde_json::to_vec(
                &json!({"jsonrpc":"2.0","id":id,"result":result}),
            )?)
        }
    }

    #[async_trait]
    impl Connection for Fixture {
        fn endpoint(&self) -> &str {
            &self.endpoint
        }

        async fn send_read(&mut self, proof: &ReadCall, id: u32) -> Result<Vec<u8>> {
            self.reads.push(proof.body(id));
            if let Some(revoke) = &self.revoke_on_read {
                revoke.store(false, Ordering::Relaxed);
            }
            Ok(serde_json::to_vec(
                &json!({"jsonrpc":"2.0","id":id,"result":self.result}),
            )?)
        }
    }

    fn schema() -> Value {
        json!({"type":"object","required":["limit"],"properties":{"limit":{"type":"integer","minimum":1}},"additionalProperties":false})
    }

    fn fixture() -> (Fixture, Gate, Scope) {
        let scope = Scope {
            workspace: "T1".into(),
            generation: 1,
            channel: "C1".into(),
            opt_in: Uuid::nil(),
            plugin: "sample".into(),
            connection: "shared".into(),
            approval: Uuid::nil(),
            endpoint: ENDPOINT.into(),
            fingerprint: "a".repeat(64),
        };
        (
            Fixture {
                endpoint: ENDPOINT.into(),
                live_schema: schema(),
                result: json!({"resultType":"complete","structuredContent":{"count":3}}),
                reads: vec![],
                listed: 0,
                revoke_on_list: None,
                revoke_on_read: None,
            },
            Gate(Arc::new(AtomicBool::new(true)), scope.clone()),
            scope,
        )
    }

    fn snapshot(access: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "endpoint":ENDPOINT,
            "fingerprint":"a".repeat(64),
            "tools":[{"tool":{"name":"query","description":"","input_schema":schema()},"access":access}]
        })).unwrap()
    }

    #[tokio::test]
    async fn exact_approved_read_runs_once_on_the_same_checked_connection() {
        let (mut connection, gate, scope) = fixture();
        let result = invoke_on(
            &mut connection,
            &gate,
            &scope,
            &snapshot("read"),
            "query",
            json!({"limit":3}),
        )
        .await
        .unwrap();
        assert_eq!(result["structuredContent"]["count"], 3);
        assert_eq!(connection.listed, 1);
        assert_eq!(connection.reads.len(), 1);
        assert_eq!(connection.reads[0]["method"], "tools/call");
        assert_eq!(connection.reads[0]["params"]["name"], "query");
        assert_eq!(
            connection.reads[0]["params"]["arguments"],
            json!({"limit":3})
        );
    }

    #[tokio::test]
    async fn no_request_without_opt_in_and_no_call_for_other_names_writes_or_bad_arguments() {
        for case in [
            "no grant",
            "other channel",
            "replacement approval",
            "endpoint",
            "unknown",
            "write",
            "bad arguments",
        ] {
            let (mut connection, mut gate, scope) = fixture();
            match case {
                "no grant" => gate.0.store(false, Ordering::Relaxed),
                "other channel" => gate.1.channel = "C2".into(),
                "replacement approval" => gate.1.approval = Uuid::new_v4(),
                "endpoint" => connection.endpoint = "https://other.test/mcp".into(),
                _ => (),
            }
            let name = if case == "unknown" { "other" } else { "query" };
            let access = if case == "write" { "write" } else { "read" };
            let args = if case == "bad arguments" {
                json!({"limit": "large"})
            } else {
                json!({"limit": 3})
            };
            assert!(
                invoke_on(
                    &mut connection,
                    &gate,
                    &scope,
                    &snapshot(access),
                    name,
                    args
                )
                .await
                .is_err(),
                "{case}"
            );
            assert!(connection.reads.is_empty(), "{case}");
            assert_eq!(connection.listed, 0, "{case}");
        }
    }

    #[tokio::test]
    async fn changed_schema_or_revoked_opt_in_blocks_the_request_after_discovery() {
        for changed in [true, false] {
            let (mut connection, gate, scope) = fixture();
            if changed {
                connection.live_schema["properties"]["limit"]["maximum"] = json!(100);
            } else {
                connection.revoke_on_list = Some(gate.0.clone());
            }
            assert!(
                invoke_on(
                    &mut connection,
                    &gate,
                    &scope,
                    &snapshot("read"),
                    "query",
                    json!({"limit":3})
                )
                .await
                .is_err()
            );
            assert_eq!(connection.listed, 1);
            assert!(connection.reads.is_empty());
        }
    }

    #[tokio::test]
    async fn revocation_or_input_request_never_returns_result_or_replays_call() {
        for revoked in [false, true] {
            let (mut connection, gate, scope) = fixture();
            if revoked {
                connection.revoke_on_read = Some(gate.0.clone());
            } else {
                connection.result["resultType"] = json!("input_required");
                connection.result["inputRequests"] = json!([{}]);
            }
            assert!(
                invoke_on(
                    &mut connection,
                    &gate,
                    &scope,
                    &snapshot("read"),
                    "query",
                    json!({"limit":3})
                )
                .await
                .is_err()
            );
            assert_eq!(connection.reads.len(), 1);
        }
    }
}
