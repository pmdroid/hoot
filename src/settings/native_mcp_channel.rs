//! Native MCP approval and explicit channel grant are separate boundaries.
//! Only a live turn admitted with a reviewed header/anonymous read grant can
//! request a credential from the scoped database function.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Body, Bundle, native_mcp::credential_purpose, parse};
use crate::{
    ApiError, App, Job, Stage, audit, auth,
    broker::{
        Guard,
        mcp::{
            catalog_review::Tool,
            native_discovery::{self, NativeReadApproval},
            native_draft::{AuthDraft, Draft, Validated},
            native_policy::NativePolicy,
        },
    },
    channels,
    policy::Operation,
    visuals, worker,
};

type Private = Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError>;
type Candidate = (Option<i64>, Option<Uuid>, Option<Uuid>, Option<Uuid>);

pub(super) fn routes() -> Router<App> {
    Router::new().route("/api/channels/{channel}/native-mcp", get(active).post(set))
}

fn private(value: Value) -> Private {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(value)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    expected_scope_revision: i64,
    expected_grant: Option<Uuid>,
    // Null means disable. It cannot create a scope.
    approval: Option<Uuid>,
}

#[derive(sqlx::FromRow, Serialize)]
struct Grant {
    id: Uuid,
    approval: Uuid,
    connection: Uuid,
}

async fn active(
    State(app): State<App>,
    Path(channel): Path<String>,
    headers: HeaderMap,
) -> Private {
    let actor = auth::require(&app, &headers, false).await?;
    channel_member(&app, &actor.actor, &channel).await?;
    let candidate: Option<Candidate> = sqlx::query_as(
        "SELECT CASE WHEN cs.active AND w.active THEN cs.scope_revision END,
                    x.id,x.approval,x.connection
             FROM channel_settings cs JOIN workspace w USING(team_id,generation)
             LEFT JOIN LATERAL (
               SELECT g.id,g.approval_id AS approval,a.connection_id AS connection
               FROM native_mcp_channel_reads g
               JOIN native_mcp_catalog_current_approvals a ON a.id=g.approval_id
                  AND (a.team_id,a.generation)=(g.team_id,g.generation)
               WHERE (g.team_id,g.generation,g.channel,g.scope_revision)
                     =(cs.team_id,cs.generation,cs.channel,cs.scope_revision)
                 AND a.oauth_actor IS NULL
             ) x ON cs.active AND w.active
             WHERE cs.team_id=$1 AND cs.generation=$2 AND cs.channel=$3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_optional(&app.db)
    .await?;
    let (scope_revision, id, approval, connection) = candidate.unwrap_or_default();
    let grant = match (id, approval, connection) {
        (Some(id), Some(approval), Some(connection)) => Some(Grant {
            id,
            approval,
            connection,
        }),
        _ => None,
    };
    private(json!({"scope_revision":scope_revision,"grant":grant}))
}

async fn channel_member(app: &App, actor: &str, channel: &str) -> Result<(), ApiError> {
    if !crate::slack::valid_id(channel, "C") {
        return Err(ApiError::forbidden());
    }
    app.slack
        .channel(channel, Some(actor))
        .await
        .map_err(|_| ApiError::forbidden())?;
    Ok(())
}

async fn set(
    State(app): State<App>,
    Path(channel): Path<String>,
    headers: HeaderMap,
    body: Body<Change>,
) -> Private {
    let actor = auth::require(&app, &headers, true).await?;
    let input = parse(body)?;
    channel_member(&app, &actor.actor, &channel).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &actor).await?;
    // Channel changes and all native grant changes lock the workspace before
    // editing a scope; no competing enable can silently replace an intent.
    let scope_revision: Option<i64> = sqlx::query_scalar(
        "SELECT cs.scope_revision FROM channel_settings cs JOIN workspace w USING(team_id,generation)
         WHERE cs.team_id=$1 AND cs.generation=$2 AND cs.channel=$3 AND cs.active AND w.active
         FOR UPDATE OF cs",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&channel)
    .fetch_optional(&mut *tx)
    .await?;
    if scope_revision != Some(input.expected_scope_revision) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Native MCP channel scope changed. Refresh and try again.",
        ));
    }
    let observed: Option<Uuid> = sqlx::query_scalar(
        "SELECT g.id FROM native_mcp_channel_reads g
         JOIN native_mcp_catalog_current_approvals a ON a.id=g.approval_id
            AND (a.team_id,a.generation)=(g.team_id,g.generation)
         JOIN channel_settings cs ON (cs.team_id,cs.generation,cs.channel,cs.scope_revision)
            =(g.team_id,g.generation,g.channel,g.scope_revision) AND cs.active
         JOIN workspace w ON (w.team_id,w.generation)=(g.team_id,g.generation) AND w.active
         WHERE g.team_id=$1 AND g.generation=$2 AND g.channel=$3 AND a.oauth_actor IS NULL",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&channel)
    .fetch_optional(&mut *tx)
    .await?;
    if observed != input.expected_grant {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Native MCP channel access changed. Refresh and try again.",
        ));
    }
    sqlx::query(
        "DELETE FROM native_mcp_channel_reads WHERE team_id=$1 AND generation=$2 AND channel=$3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&channel)
    .execute(&mut *tx)
    .await?;

    let grant = if let Some(approval) = input.approval {
        let id = Uuid::new_v4();
        let connection: Option<Uuid> = sqlx::query_scalar(
            "WITH stored AS (
              INSERT INTO native_mcp_channel_reads(id,team_id,generation,channel,scope_revision,approval_id,actor)
              SELECT $4,cs.team_id,cs.generation,cs.channel,cs.scope_revision,a.id,$6
              FROM channel_settings cs
              JOIN workspace w ON (w.team_id,w.generation)=(cs.team_id,cs.generation) AND w.active
              JOIN native_mcp_catalog_current_approvals a ON (a.team_id,a.generation)=(cs.team_id,cs.generation)
              JOIN native_mcp_connections c ON (c.team_id,c.generation,c.id,c.revision,c.endpoint)
                =(a.team_id,a.generation,a.connection_id,a.revision,a.endpoint)
              WHERE cs.team_id=$1 AND cs.generation=$2 AND cs.channel=$3 AND cs.active
                AND a.id=$5 AND a.read_count>0 AND a.oauth_actor IS NULL AND c.auth->>'kind' IN ('headers','none')
              RETURNING approval_id)
             SELECT a.connection_id FROM stored s JOIN native_mcp_catalog_approvals a ON a.id=s.approval_id",
        ).bind(&app.config.team_id).bind(app.config.generation).bind(&channel)
          .bind(id).bind(approval).bind(&actor.actor).fetch_optional(&mut *tx).await?;
        let connection = connection.ok_or_else(|| {
            ApiError::bad("Choose a current native MCP approval with explicitly approved reads and a shared header or anonymous connection.")
        })?;
        Some(Grant {
            id,
            approval,
            connection,
        })
    } else {
        None
    };
    let action = if grant.is_some() {
        "native_mcp.channel_read_enabled"
    } else {
        "native_mcp.channel_read_disabled"
    };
    audit(&mut tx, &app.config.team_id, &actor.actor, action).await?;
    tx.commit().await?;
    private(json!({"scope_revision":scope_revision,"grant":grant}))
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct Scope {
    grant: Uuid,
    approval: Uuid,
    pub(crate) connection: Uuid,
    revision: i64,
    endpoint: String,
    credential_instance: String,
    fingerprint: String,
}

#[derive(sqlx::FromRow)]
struct Live {
    grant_id: Uuid,
    approval_id: Uuid,
    connection_id: Uuid,
    revision: i64,
    endpoint: String,
    credential_instance: String,
    fingerprint: String,
    read_count: i32,
    key_id: Option<String>,
    snapshot: Option<Vec<u8>>,
    display_name: String,
    auth: Value,
    credential_key_id: Option<String>,
    credential_nonce: Option<Vec<u8>>,
    credential_ciphertext: Option<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    connection: Uuid,
    revision: i64,
    endpoint: String,
    credential_instance: String,
    fingerprint: String,
    tools: Vec<Selected>,
    // Approvals sealed before connection policies existed have none.
    #[serde(default)]
    policy: NativePolicy,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selected {
    tool: Tool,
    access: String,
}

impl Live {
    fn scope(&self) -> Scope {
        Scope {
            grant: self.grant_id,
            approval: self.approval_id,
            connection: self.connection_id,
            revision: self.revision,
            endpoint: self.endpoint.clone(),
            credential_instance: self.credential_instance.clone(),
            fingerprint: self.fingerprint.clone(),
        }
    }

    fn snapshot(&self, app: &App) -> Result<Snapshot> {
        let bytes = visuals::open(
            &app.config,
            self.key_id.as_deref().context("approval key unavailable")?,
            self.approval_id,
            "native_mcp_catalog/v1",
            self.snapshot
                .as_deref()
                .filter(|x| x.len() <= 550_000)
                .context("approval unavailable")?,
        )?;
        let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        ensure!(
            snapshot.connection == self.connection_id
                && snapshot.revision == self.revision
                && snapshot.endpoint == self.endpoint
                && snapshot.credential_instance == self.credential_instance
                && snapshot.fingerprint == self.fingerprint
                && snapshot.tools.len() <= 512
                && snapshot
                    .tools
                    .iter()
                    .filter(|entry| entry.access == "read")
                    .count()
                    == self.read_count as usize
                && snapshot.policy.check_limits().is_ok(),
            "native MCP approval changed"
        );
        Ok(snapshot)
    }

    fn transport(self, app: &App) -> Result<(Validated, mcp_http::header::HeaderMap)> {
        let draft = Draft {
            display_name: self.display_name,
            endpoint: self.endpoint.clone(),
            auth: serde_json::from_value(self.auth.clone())?,
        }
        .validate()?;
        let values: BTreeMap<String, Zeroizing<String>> = match (
            draft.auth(),
            self.credential_key_id,
            self.credential_nonce,
            self.credential_ciphertext,
        ) {
            (AuthDraft::None, None, None, None) => BTreeMap::new(),
            (AuthDraft::Headers { .. }, Some(key_id), Some(nonce), Some(ciphertext)) => {
                let b = Bundle {
                    revision: self.revision,
                    key_id,
                    nonce,
                    ciphertext,
                };
                let data = Zeroizing::new(b.open(
                    &app.config,
                    "native_mcp",
                    &credential_purpose(
                        app.config.generation,
                        self.connection_id,
                        &self.endpoint,
                        &self.auth,
                    )?,
                )?);
                serde_json::from_str(&data)?
            }
            _ => anyhow::bail!("unsupported native MCP runtime credential"),
        };
        let headers = draft.headers(&values)?;
        Ok((draft, headers))
    }
}

async fn live(
    app: &App,
    job: &Job,
    expected: Option<Uuid>,
    with_headers: bool,
) -> Result<Option<Live>> {
    if job.scheduled
        || job.watch_parent.is_some()
        || job.mcp_ticket.is_some()
        || job.edit_of.is_some()
        || job.proposal.is_some()
        || !job.tools
    {
        return Ok(None);
    }
    Ok(
        sqlx::query_as("SELECT * FROM public.hoot_native_mcp_live_read($1,$2,$3,$4,$5)")
            .bind(job.id)
            .bind(job.token)
            .bind(job.stage.as_str())
            .bind(expected)
            .bind(with_headers)
            .fetch_optional(&app.db)
            .await?,
    )
}

async fn policy(app: &App, job: &Job, endpoint: &str) -> Result<()> {
    // Do not transmute a native grant into a bundled plugin grant. Reuse
    // the main channel audience/scope and per-origin egress checks.
    worker::authorized(app, job, &[Operation::Discover]).await?;
    let origin = url::Url::parse(endpoint)?.origin().ascii_serialization();
    ensure!(
        channels::network_allowed(app, &job.team_id, job.generation, &job.channel, &origin).await?,
        "native MCP channel network policy denied"
    );
    Ok(())
}

pub(crate) fn tool_hint(name: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(name.as_bytes()))
}

/// Optional UX hint. Authorizing a discovery/read never depends on history.
pub(crate) async fn recent_tools(app: &App, job: &Job, scope: &Scope) -> Vec<String> {
    if job.ts == job.root || job.scheduled || job.watch_parent.is_some() {
        return Vec::new();
    }
    let found = tokio::time::timeout(
        std::time::Duration::from_millis(350),
        sqlx::query_scalar::<_, Vec<String>>(
            "SELECT public.hoot_native_mcp_recent_tools($1,$2,$3)",
        )
        .bind(job.id)
        .bind(job.token)
        .bind(scope.grant)
        .fetch_one(&app.db),
    )
    .await
    .ok()
    .and_then(|result| result.ok());
    // Counts only. A missing optional privilege or a slow query falls back to BM25.
    tracing::info!(
        event = "native_mcp.recent",
        outcome = if found.is_some() {
            "read"
        } else {
            "unavailable"
        },
        hints = found.as_ref().map_or(0, Vec::len),
        "follow-up tool hints"
    );
    found.unwrap_or_default()
}

pub(crate) async fn record_tool_hint(run: &(App, Job), scope: &Scope, name: &str) {
    // Called only after the mandatory guarded delivery receipt succeeded.
    // An installation missing this optional privilege does not lose the result.
    let (app, job) = run;
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(250),
        sqlx::query_scalar::<_, bool>("SELECT public.hoot_native_mcp_record_tool($1,$2,$3,$4)")
            .bind(job.id)
            .bind(job.token)
            .bind(scope.grant)
            .bind(tool_hint(name))
            .fetch_one(&app.db),
    )
    .await;
}

pub(crate) async fn offer(app: &App, job: &Job) -> Result<Option<(Scope, String, Vec<Tool>)>> {
    let Some(live) = live(app, job, None, false).await? else {
        return Ok(None);
    };
    policy(app, job, &live.endpoint).await?;
    let snapshot = live.snapshot(app)?;
    let tools = snapshot
        .tools
        .into_iter()
        .filter_map(|selected| (selected.access == "read").then_some(selected.tool))
        .collect();
    Ok(Some((live.scope(), live.display_name, tools)))
}

struct LiveGuard {
    run: Arc<(App, Job)>,
    scope: Scope,
}

#[async_trait::async_trait]
impl Guard for LiveGuard {
    async fn check(&self) -> Result<()> {
        let (app, job) = &*self.run;
        let next = live(app, job, Some(self.scope.grant), false)
            .await?
            .context("native MCP grant revoked")?;
        ensure!(next.scope() == self.scope, "native MCP connection changed");
        // A legacy session can issue multiple frames before returning the
        // peer. Recheck the current audience on every frame as well.
        crate::policy::verify_audience(app, job).await?;
        let origin = url::Url::parse(&next.endpoint)?
            .origin()
            .ascii_serialization();
        ensure!(
            channels::network_allowed(app, &job.team_id, job.generation, &job.channel, &origin)
                .await?,
            "native MCP channel network policy denied"
        );
        Ok(())
    }

    async fn check_target(&self, url: &url::Url) -> Result<()> {
        ensure!(
            url.as_str() == self.scope.endpoint,
            "native MCP transport target changed"
        );
        Ok(())
    }
}

pub(crate) async fn invoke(
    run: Arc<(App, Job)>,
    scope: Scope,
    name: &str,
    arguments: Value,
) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(12), async {
        let (app, job) = &*run;
        policy(app, job, &scope.endpoint).await?;
        let live = live(app, job, Some(scope.grant), true)
            .await?
            .context("native MCP grant revoked")?;
        ensure!(live.scope() == scope, "native MCP connection changed");
        let sealed = live.snapshot(app)?;
        let mut chosen = sealed.tools.iter().filter(|entry| entry.tool.name == name);
        let tool = chosen
            .next()
            .filter(|entry| entry.access == "read")
            .context("MCP tool is not an approved read")?;
        ensure!(
            chosen.next().is_none()
                && serde_json::to_vec(&arguments)?.len() <= 16384
                && crate::agent::plugin::valid_native_tool_args(
                    &tool.tool.input_schema,
                    &arguments
                ),
            "MCP schema or arguments changed"
        );
        // Deny before resolving or contacting the server. Checked again
        // when the exact frame is prepared.
        sealed.policy.for_tool(name).check_arguments(&arguments)?;
        let (draft, headers) = live.transport(app)?;
        let guard = Arc::new(LiveGuard {
            run: run.clone(),
            scope: scope.clone(),
        });
        let approval = NativeReadApproval {
            id: scope.connection,
            revision: scope.revision,
            fingerprint: &scope.fingerprint,
            tool: &tool.tool,
            read_only: true,
            workspace: &job.team_id,
            generation: job.generation,
            credential_instance: &scope.credential_instance,
            policy: &sealed.policy,
        };
        let result = {
            #[cfg(test)]
            let fixture = app.setup.endpoint.as_deref();
            #[cfg(not(test))]
            let fixture: Option<&str> = None;
            if let Some(fixture) = fixture {
                #[cfg(test)]
                {
                    native_discovery::invoke_fixture(
                        approval,
                        draft.endpoint(),
                        fixture,
                        headers,
                        guard.clone(),
                        arguments,
                    )
                    .await?
                }
                #[cfg(not(test))]
                {
                    let _ = fixture;
                    unreachable!()
                }
            } else {
                let host = draft
                    .endpoint()
                    .host_str()
                    .context("MCP endpoint unavailable")?;
                let ips: Vec<_> = tokio::net::lookup_host((host, 443))
                    .await?
                    .map(|x| x.ip())
                    .take(17)
                    .collect();
                let target = draft.pin(&ips)?;
                native_discovery::invoke_read(approval, &target, headers, guard.clone(), arguments)
                    .await?
            }
        };
        guard.check().await?;
        policy(app, job, &scope.endpoint).await?;
        let stored: bool =
            sqlx::query_scalar("SELECT public.hoot_native_mcp_record_read($1,$2,$3)")
                .bind(job.id)
                .bind(job.token)
                .bind(scope.grant)
                .fetch_one(&app.db)
                .await?;
        ensure!(
            stored,
            "native MCP grant revoked before releasing tool result"
        );
        Ok(result)
    })
    .await
    .context("native MCP read timed out")?
}

pub(crate) async fn check_delivery(app: &App, job: &Job) -> Result<()> {
    if job.stage != Stage::Send {
        return Ok(());
    }
    let used: Option<Vec<Uuid>> =
        sqlx::query_scalar("SELECT public.hoot_native_mcp_delivery_read($1,$2)")
            .bind(job.id)
            .bind(job.token)
            .fetch_one(&app.db)
            .await?;
    let used = used.context("delivery lease lost")?;
    if let Some(id) = used.first() {
        let pin = live(app, job, Some(*id), false)
            .await?
            .context("native MCP access was revoked")?;
        // The worker has separately verified the base channel authorization
        // before delivering; only recheck the additional native network grant.
        let url = url::Url::parse(&pin.endpoint)?;
        ensure!(
            channels::network_allowed(
                app,
                &job.team_id,
                job.generation,
                &job.channel,
                &url.origin().ascii_serialization()
            )
            .await?,
            "native MCP delivery network policy changed"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_snapshots_without_a_policy_still_open() {
        let tool = json!({"tool":{"name":"get_item","description":"","input_schema":{"type":"object"}},"access":"read"});
        let old = json!({
            "connection":Uuid::nil(),"revision":1,"endpoint":"https://mcp.example.com/mcp",
            "credential_instance":"v1:test","fingerprint":"0".repeat(64),"tools":[tool],
        });
        let snapshot: Snapshot = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(snapshot.policy, NativePolicy::default());
        let mut current = old.clone();
        current["policy"] =
            json!({"tools":{"get_item":{"arguments":[{"pointer":"/id","one_of":["a"]}]}}});
        let snapshot: Snapshot = serde_json::from_value(current).unwrap();
        assert!(
            snapshot
                .policy
                .for_tool("get_item")
                .check_arguments(&json!({"id":"b"}))
                .is_err()
        );
        let mut unknown = old;
        unknown["policies"] = json!({});
        assert!(serde_json::from_value::<Snapshot>(unknown).is_err());
    }
}
