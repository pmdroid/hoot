//! Native MCP approval and explicit channel grant are separate boundaries.
//! Only a live turn admitted with a reviewed header/anonymous read grant can
//! request a credential from the scoped database function. A native
//! connection acts as its own shared (system) account: writes need the
//! grant's separate write switch, then go through the channel's write policy
//! and the same durable approval path as plugin writes.
//!
//! A channel may share several connections. Each grant is independent (its
//! own approval, scope revision, write switch and connection policy); a run
//! pins every live grant at admission and every call, write and delivery
//! rechecks only the grant it used.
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

pub(super) fn routes() -> Router<App> {
    Router::new().route("/api/channels/{channel}/native-mcp", get(active).post(set))
}

fn private(value: Value) -> Private {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(value)))
}

/// Most connections one channel may share. Each adds its reviewed tools to
/// every turn's retrieval index.
const MAX_GRANTS: usize = 16;

/// One change to one grant. `expected_grant` names the grant this replaces
/// or removes; without it the change adds a grant for another connection.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    expected_scope_revision: i64,
    expected_grant: Option<Uuid>,
    // Null removes `expected_grant`. It cannot create a scope.
    approval: Option<Uuid>,
    /// Also allow the approval's write tools. Off unless asked for.
    #[serde(default)]
    writes: bool,
}

#[derive(sqlx::FromRow, Serialize)]
struct Grant {
    id: Uuid,
    approval: Uuid,
    connection: Uuid,
    writes: bool,
}

/// The live grants of the channel's current scope, by connection.
async fn grants(
    db: &mut sqlx::PgConnection,
    app: &App,
    channel: &str,
) -> Result<Vec<Grant>, ApiError> {
    Ok(sqlx::query_as(
        "SELECT g.id,g.approval_id AS approval,a.connection_id AS connection,g.writes
         FROM native_mcp_channel_reads g
         JOIN native_mcp_catalog_current_approvals a ON a.id=g.approval_id
            AND (a.team_id,a.generation)=(g.team_id,g.generation)
         JOIN channel_settings cs ON (cs.team_id,cs.generation,cs.channel,cs.scope_revision)
            =(g.team_id,g.generation,g.channel,g.scope_revision) AND cs.active
         JOIN workspace w ON (w.team_id,w.generation)=(g.team_id,g.generation) AND w.active
         WHERE g.team_id=$1 AND g.generation=$2 AND g.channel=$3 AND a.oauth_actor IS NULL
         ORDER BY a.connection_id,g.id",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_all(db)
    .await?)
}

async fn active(
    State(app): State<App>,
    Path(channel): Path<String>,
    headers: HeaderMap,
) -> Private {
    let actor = auth::require(&app, &headers, false).await?;
    channel_member(&app, &actor.actor, &channel).await?;
    let mut db = app.db.acquire().await?;
    let scope_revision: Option<i64> = sqlx::query_scalar(
        "SELECT cs.scope_revision FROM channel_settings cs JOIN workspace w USING(team_id,generation)
         WHERE cs.team_id=$1 AND cs.generation=$2 AND cs.channel=$3 AND cs.active AND w.active",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&channel)
    .fetch_optional(&mut *db)
    .await?;
    let grants = if scope_revision.is_some() {
        grants(&mut db, &app, &channel).await?
    } else {
        Vec::new()
    };
    private(json!({"scope_revision":scope_revision,"grants":grants}))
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

fn changed() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "Native MCP channel access changed. Refresh and try again.",
    )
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
    // Channel changes and all native grant changes lock the channel before
    // editing a scope; no competing change can silently replace an intent.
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
    let live = grants(&mut tx, &app, &channel).await?;
    let replaced = match input.expected_grant {
        Some(expected) => Some(
            live.iter()
                .find(|grant| grant.id == expected)
                .ok_or_else(changed)?,
        ),
        None => None,
    };
    if replaced.is_none() && input.approval.is_none() {
        return Err(ApiError::bad("Choose the grant to remove."));
    }
    if let Some(approval) = input.approval {
        // One grant per approval, and so per connection. Another grant of
        // the same connection is changed through its own id, never twice.
        if live
            .iter()
            .any(|grant| grant.approval == approval && Some(grant.id) != input.expected_grant)
        {
            return Err(changed());
        }
        if replaced.is_none() && live.len() >= MAX_GRANTS {
            return Err(ApiError::bad(
                "This channel already shares the most MCP connections allowed. Remove one first.",
            ));
        }
    }
    let removed = replaced.map(|grant| grant.connection);
    // Remove only the replaced grant and rows no live scope can use (an
    // older channel scope or an approval that is no longer current). Every
    // other live grant of the channel stays exactly as it was.
    let keep: Vec<Uuid> = live
        .iter()
        .map(|grant| grant.id)
        .filter(|id| Some(*id) != input.expected_grant)
        .collect();
    sqlx::query(
        "DELETE FROM native_mcp_channel_reads
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND NOT (id = ANY($4))",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&channel)
    .bind(&keep)
    .execute(&mut *tx)
    .await?;

    let grant = if let Some(approval) = input.approval {
        let id = Uuid::new_v4();
        let connection: Option<Uuid> = sqlx::query_scalar(
            "WITH stored AS (
              INSERT INTO native_mcp_channel_reads(id,team_id,generation,channel,scope_revision,approval_id,actor,writes)
              SELECT $4,cs.team_id,cs.generation,cs.channel,cs.scope_revision,a.id,$6,$7
              FROM channel_settings cs
              JOIN workspace w ON (w.team_id,w.generation)=(cs.team_id,cs.generation) AND w.active
              JOIN native_mcp_catalog_current_approvals a ON (a.team_id,a.generation)=(cs.team_id,cs.generation)
              JOIN native_mcp_connections c ON (c.team_id,c.generation,c.id,c.revision,c.endpoint)
                =(a.team_id,a.generation,a.connection_id,a.revision,a.endpoint)
              WHERE cs.team_id=$1 AND cs.generation=$2 AND cs.channel=$3 AND cs.active
                AND a.id=$5 AND a.read_count>0 AND a.oauth_actor IS NULL AND c.auth->>'kind' IN ('headers','none')
                AND (NOT $7 OR a.tool_count>a.read_count)
              RETURNING approval_id)
             SELECT a.connection_id FROM stored s JOIN native_mcp_catalog_approvals a ON a.id=s.approval_id",
        ).bind(&app.config.team_id).bind(app.config.generation).bind(&channel)
          .bind(id).bind(approval).bind(&actor.actor).bind(input.writes).fetch_optional(&mut *tx).await?;
        let connection = connection.ok_or_else(|| {
            ApiError::bad("Choose a current native MCP approval with explicitly approved reads (and, for writes, an approved write tool) and a shared header or anonymous connection.")
        })?;
        Some(Grant {
            id,
            approval,
            connection,
            writes: input.writes,
        })
    } else {
        None
    };
    let action = match &grant {
        Some(grant) if grant.writes => "native_mcp.channel_write_enabled",
        Some(_) => "native_mcp.channel_read_enabled",
        None => "native_mcp.channel_read_disabled",
    };
    audit(&mut tx, &app.config.team_id, &actor.actor, action).await?;
    let all = grants(&mut tx, &app, &channel).await?;
    tx.commit().await?;
    tracing::info!(
        event = "native_mcp.channel_grant",
        action,
        connection = %grant.as_ref().map(|g| g.connection).or(removed).unwrap_or_default(),
        grants = all.len(),
        "native MCP channel grant changed"
    );
    private(json!({"scope_revision":scope_revision,"grant":grant,"grants":all}))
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
        let snapshot = open_snapshot(
            app,
            self.approval_id,
            self.key_id.as_deref(),
            self.snapshot.as_deref(),
        )?;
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

    /// Whether the grant still allows writes. The caller also compares the
    /// scope, so a regranted channel never inherits an earlier switch.
    async fn writes(&self, app: &App, job: &Job) -> Result<bool> {
        Ok(live_write(app, job, self.grant_id, false)
            .await?
            .is_some_and(|next| next.scope() == self.scope()))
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

fn open_snapshot(
    app: &App,
    approval: Uuid,
    key_id: Option<&str>,
    sealed: Option<&[u8]>,
) -> Result<Snapshot> {
    let bytes = visuals::open(
        &app.config,
        key_id.context("approval key unavailable")?,
        approval,
        "native_mcp_catalog/v1",
        sealed
            .filter(|x| x.len() <= 550_000)
            .context("approval unavailable")?,
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Runs that may use a native grant at all.
fn eligible(job: &Job) -> bool {
    !(job.scheduled
        || job.watch_parent.is_some()
        || job.mcp_ticket.is_some()
        || job.edit_of.is_some()
        || job.proposal.is_some()
        || !job.tools)
}

/// One pinned grant of the run, while it is still live.
async fn live(app: &App, job: &Job, expected: Uuid, with_headers: bool) -> Result<Option<Live>> {
    if !eligible(job) {
        return Ok(None);
    }
    pinned(app, job, expected, with_headers).await
}

/// The database's own checks only: the lease, stage, scope and the grant.
async fn pinned(app: &App, job: &Job, expected: Uuid, with_headers: bool) -> Result<Option<Live>> {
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

/// Every pinned grant of the run that is still live, by connection. Never
/// with credentials.
async fn live_all(app: &App, job: &Job) -> Result<Vec<Live>> {
    if !eligible(job) {
        return Ok(Vec::new());
    }
    let mut all: Vec<Live> = sqlx::query_as(
        "SELECT * FROM public.hoot_native_mcp_live_read($1,$2,$3,NULL,false)
         ORDER BY connection_id,grant_id",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(job.stage.as_str())
    .fetch_all(&app.db)
    .await?;
    all.truncate(MAX_GRANTS);
    Ok(all)
}

/// The same live grant as [`live`], only while its write switch is on and
/// only for an interactive run in its read stage.
async fn live_write(
    app: &App,
    job: &Job,
    expected: Uuid,
    with_headers: bool,
) -> Result<Option<Live>> {
    if !eligible(job) || job.stage != Stage::Read {
        return Ok(None);
    }
    Ok(
        sqlx::query_as("SELECT * FROM public.hoot_native_mcp_live_write($1,$2,$3,$4)")
            .bind(job.id)
            .bind(job.token)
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
    network(app, job, endpoint).await
}

/// The channel's egress rule for one connection's origin.
async fn network(app: &App, job: &Job, endpoint: &str) -> Result<()> {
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

/// The reviewed tools a run may be offered: the approved reads and, where
/// the grant's write switch is on, the approved writes.
pub(crate) struct Offered {
    pub(crate) scope: Scope,
    pub(crate) display: String,
    pub(crate) reads: Vec<Tool>,
    pub(crate) writes: Vec<Tool>,
}

/// The tools of every live grant the run pinned, by connection. A grant
/// whose origin the channel's network rule blocks, or whose approval no
/// longer opens, is left out without affecting the others.
pub(crate) async fn offer(app: &App, job: &Job) -> Result<Vec<Offered>> {
    let all = live_all(app, job).await?;
    if all.is_empty() {
        return Ok(Vec::new());
    }
    worker::authorized(app, job, &[Operation::Discover]).await?;
    let mut offered = Vec::with_capacity(all.len());
    for live in all {
        let skip = |reason: &'static str| {
            tracing::warn!(
                event = "native_mcp.offer",
                reason,
                grant = %live.grant_id,
                connection = %live.connection_id,
                "native MCP connection not offered"
            );
        };
        if network(app, job, &live.endpoint).await.is_err() {
            skip("network");
            continue;
        }
        let Ok(snapshot) = live.snapshot(app) else {
            skip("approval");
            continue;
        };
        let writes = live.writes(app, job).await.unwrap_or(false);
        let (mut reads, mut approved) = (Vec::new(), Vec::new());
        for selected in snapshot.tools {
            match selected.access.as_str() {
                "read" => reads.push(selected.tool),
                "write" if writes => approved.push(selected.tool),
                _ => {}
            }
        }
        offered.push(Offered {
            scope: live.scope(),
            display: live.display_name,
            reads,
            writes: approved,
        });
    }
    Ok(offered)
}

struct LiveGuard {
    run: Arc<(App, Job)>,
    scope: Scope,
    /// A write also needs the grant's write switch at every frame.
    write: bool,
}

#[async_trait::async_trait]
impl Guard for LiveGuard {
    async fn check(&self) -> Result<()> {
        let (app, job) = &*self.run;
        let next = if self.write {
            live_write(app, job, self.scope.grant, false).await?
        } else {
            live(app, job, self.scope.grant, false).await?
        }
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
    let (grant, connection) = (scope.grant, scope.connection);
    let result = read(run, scope, name, arguments).await;
    // Ids and the reviewed tool name only, never arguments or results.
    tracing::info!(
        event = "native_mcp.read",
        outcome = if result.is_ok() { "returned" } else { "unavailable" },
        grant = %grant,
        connection = %connection,
        tool = %name,
        "native MCP read"
    );
    result
}

async fn read(run: Arc<(App, Job)>, scope: Scope, name: &str, arguments: Value) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(12), async {
        let (app, job) = &*run;
        policy(app, job, &scope.endpoint).await?;
        let live = live(app, job, scope.grant, true)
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
            write: false,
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

/// Write receipts share `plugin_write_receipts`; no plugin ID has a hyphen.
pub(crate) const RECEIPT_SOURCE: &str = "native-mcp";
/// Longest argument preview a person is asked to approve.
const MAX_PREVIEW: usize = 6000;

/// The channel write-policy key of one approved write. It names the exact
/// approval, so a new approval never inherits an earlier exception.
pub(crate) fn write_key(approval: Uuid, tool: &str) -> String {
    format!("{RECEIPT_SOURCE}/{approval}/{tool}")
}

impl Scope {
    /// Bind a model-proposed write to this exact grant and approval.
    pub(crate) fn write(&self, tool: &str, args: Value) -> crate::tools::NativeWrite {
        crate::tools::NativeWrite {
            version: crate::tools::NATIVE_WRITE_VERSION,
            grant: self.grant,
            approval: self.approval,
            connection: self.connection,
            revision: self.revision,
            fingerprint: self.fingerprint.clone(),
            tool: tool.to_owned(),
            args,
        }
    }
}

/// Ids and the reviewed tool name only, never arguments or results.
pub(crate) fn log_write(call: &crate::tools::NativeWrite, outcome: &'static str, by: &'static str) {
    tracing::info!(
        event = "native_mcp.write",
        outcome,
        approval = by,
        catalog_approval = %call.approval,
        grant = %call.grant,
        connection = %call.connection,
        tool = %call.tool,
        "native MCP write"
    );
}

/// Why a write cannot be proposed or run. Never names an argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteRefusal {
    /// The grant, approval, catalog, switch or channel changed or is gone.
    Unavailable,
    /// The reviewed schema or the connection policy denies the arguments.
    Denied,
}

struct CheckedWrite {
    live: Live,
    sealed: Snapshot,
    index: usize,
    target: Value,
}

/// Every check a write needs before anything is sent: live run, audience,
/// channel network rule, grant and write switch, the exact approval and its
/// sealed write entry, the reviewed schema and the connection policy.
async fn check_write(
    app: &App,
    job: &Job,
    call: &crate::tools::NativeWrite,
    with_headers: bool,
) -> Result<CheckedWrite, WriteRefusal> {
    use WriteRefusal::*;
    if !call.valid() {
        return Err(Denied);
    }
    let live = live_write(app, job, call.grant, with_headers)
        .await
        .ok()
        .flatten()
        .ok_or(Unavailable)?;
    policy(app, job, &live.endpoint)
        .await
        .map_err(|_| Unavailable)?;
    let scope = live.scope();
    if (
        scope.grant,
        scope.approval,
        scope.connection,
        scope.revision,
    ) != (call.grant, call.approval, call.connection, call.revision)
        || scope.fingerprint != call.fingerprint
    {
        return Err(Unavailable);
    }
    let sealed = live.snapshot(app).map_err(|_| Unavailable)?;
    let mut chosen = sealed
        .tools
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.tool.name == call.tool);
    let (index, entry) = chosen.next().ok_or(Unavailable)?;
    if chosen.next().is_some() || entry.access != "write" {
        return Err(Unavailable);
    }
    if !crate::agent::plugin::valid_native_tool_args(&entry.tool.input_schema, &call.args) {
        return Err(Denied);
    }
    // Deny before resolving or contacting the server. Checked again when
    // the exact frame is prepared.
    sealed
        .policy
        .for_write(&call.tool)
        .check_arguments(&call.args)
        .map_err(|_| Denied)?;
    let shown = serde_json::to_string_pretty(&call.args).map_err(|_| Denied)?;
    let summary = format!(
        "Run {} on {} as the connection's shared account, with these arguments:\n{shown}",
        call.tool, live.display_name
    );
    // Bind the approval to everything a person saw and everything the
    // server will act on, including who asked and where.
    let binding = {
        use sha2::{Digest, Sha256};
        let bound = json!({
            "native_write":"v1",
            "workspace":job.team_id,"generation":job.generation,
            "channel":job.channel,"requester":job.actor,
            "grant":scope.grant,"approval":scope.approval,"connection":scope.connection,
            "revision":scope.revision,"endpoint":scope.endpoint,
            "credential_instance":scope.credential_instance,"fingerprint":scope.fingerprint,
            "tool":call.tool,"arguments":call.args,
        });
        format!("{:x}", Sha256::digest(bound.to_string().as_bytes()))
    };
    let target = json!({
        "summary":summary,
        "binding":binding,
        "key":write_key(call.approval, &call.tool),
        "shown":shown.chars().count() <= MAX_PREVIEW,
    });
    Ok(CheckedWrite {
        live,
        sealed,
        index,
        target,
    })
}

/// The exact preview a person approves, or the refusal. Changes nothing.
pub(crate) async fn preview_write(
    app: &App,
    job: &Job,
    call: &crate::tools::NativeWrite,
) -> Result<Value, WriteRefusal> {
    let checked = tokio::time::timeout(Duration::from_secs(5), check_write(app, job, call, false))
        .await
        .map_err(|_| WriteRefusal::Unavailable)??;
    Ok(checked.target)
}

/// Whether a preview can be shown in full on an approval card.
pub(crate) fn previewable(target: &Value) -> bool {
    target["shown"] == true
}

/// How a native write ended.
#[derive(Debug)]
pub(crate) enum Written {
    /// Something changed since the approval. Nothing was sent.
    Changed,
    /// Nothing was sent, or the server reported a tool error.
    Failed,
    /// The server may or may not have acted. Never retried.
    Uncertain,
    /// The server completed the write. `None` when the result is withheld.
    Succeeded(Option<Value>),
}

/// Run one approved write exactly once, as the connection's shared account.
/// `target` is the preview that was approved (by the channel policy or the
/// requester) and `receipt` names the approval; a receipt that was already
/// used never reaches the server again.
pub(crate) async fn execute_write(
    run: Arc<(App, Job)>,
    call: &crate::tools::NativeWrite,
    target: &Value,
    receipt: Uuid,
) -> Written {
    let (app, job) = &*run;
    let checked =
        match tokio::time::timeout(Duration::from_secs(5), check_write(app, job, call, true)).await
        {
            Ok(Ok(checked)) if checked.target == *target => checked,
            _ => {
                log_write(call, "changed", "approved");
                return Written::Changed;
            }
        };
    let CheckedWrite {
        live,
        sealed,
        index,
        ..
    } = checked;
    let scope = live.scope();
    let Ok((draft, headers)) = live.transport(app) else {
        return Written::Changed;
    };
    let digest = target["binding"].as_str().unwrap_or_default();
    // Durable and exactly once: a receipt that exists was already tried.
    let started = sqlx::query(
        "INSERT INTO plugin_write_receipts
         (team_id,receipt_id,plugin_id,connection_id,operation,request_digest)
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(&job.team_id)
    .bind(receipt.to_string())
    .bind(RECEIPT_SOURCE)
    .bind(call.connection.to_string())
    .bind(&call.tool)
    .bind(digest)
    .execute(&app.db)
    .await;
    if !matches!(started, Ok(ref done) if done.rows_affected() == 1) {
        log_write(call, "uncertain", "approved");
        return Written::Uncertain;
    }
    let tool = &sealed.tools[index].tool;
    let approval = NativeReadApproval {
        id: scope.connection,
        revision: scope.revision,
        fingerprint: &scope.fingerprint,
        tool,
        read_only: false,
        workspace: &job.team_id,
        generation: job.generation,
        credential_instance: &scope.credential_instance,
        policy: &sealed.policy,
    };
    let guard = Arc::new(LiveGuard {
        run: run.clone(),
        scope: scope.clone(),
        write: true,
    });
    let outcome = match native_discovery::prepare_write(&approval, call.args.clone()) {
        Err(_) => native_discovery::WriteOutcome::Failed,
        Ok(frame) => {
            #[cfg(test)]
            let fixture = app.setup.endpoint.as_deref();
            #[cfg(not(test))]
            let fixture: Option<&str> = None;
            match fixture {
                #[cfg(test)]
                Some(fixture) => {
                    native_discovery::invoke_write_fixture(
                        approval,
                        draft.endpoint(),
                        fixture,
                        headers,
                        guard,
                        frame,
                    )
                    .await
                }
                _ => match resolve(&draft).await {
                    Some(target) => {
                        native_discovery::invoke_write(approval, &target, headers, guard, frame)
                            .await
                    }
                    None => native_discovery::WriteOutcome::Failed,
                },
            }
        }
    };
    let (status, written, logged) = match outcome {
        native_discovery::WriteOutcome::Succeeded(result) => {
            ("succeeded", Written::Succeeded(result), "executed")
        }
        native_discovery::WriteOutcome::Failed => ("failed", Written::Failed, "failed"),
        native_discovery::WriteOutcome::Uncertain => ("uncertain", Written::Uncertain, "uncertain"),
    };
    // A lost update leaves the receipt started, which reads as uncertain.
    let _ = sqlx::query(
        "UPDATE plugin_write_receipts SET status=$3,finished_at=now()
         WHERE team_id=$1 AND receipt_id=$2 AND status='started'",
    )
    .bind(&job.team_id)
    .bind(receipt.to_string())
    .bind(status)
    .execute(&app.db)
    .await;
    log_write(call, logged, "approved");
    written
}

async fn resolve(draft: &Validated) -> Option<crate::broker::mcp::native_draft::PinnedTarget> {
    let host = draft.endpoint().host_str()?;
    let ips: Vec<_> =
        tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host((host, 443)))
            .await
            .ok()?
            .ok()?
            .map(|x| x.ip())
            .take(17)
            .collect();
    draft.pin(&ips).ok()
}

/// Keep a written result deliverable only while the grant stays live, like
/// a read. Only for results that reach the model.
pub(crate) async fn record_write(run: &(App, Job), call: &crate::tools::NativeWrite) -> bool {
    let (app, job) = run;
    sqlx::query_scalar::<_, bool>("SELECT public.hoot_native_mcp_record_read($1,$2,$3)")
        .bind(job.id)
        .bind(job.token)
        .bind(call.grant)
        .fetch_one(&app.db)
        .await
        .unwrap_or(false)
}

/// The write-policy keys of the channel's approved native writes, for the
/// channel write-approval screen. Empty unless the write switch is on.
pub(crate) async fn write_keys(app: &App, channel: &str) -> Vec<String> {
    type Row = (Uuid, Option<String>, Option<Vec<u8>>, Uuid);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT a.id,a.key_id,a.snapshot,a.connection_id
         FROM native_mcp_channel_reads g
         JOIN native_mcp_catalog_current_approvals a ON a.id=g.approval_id
            AND (a.team_id,a.generation)=(g.team_id,g.generation)
         JOIN channel_settings cs ON (cs.team_id,cs.generation,cs.channel,cs.scope_revision)
            =(g.team_id,g.generation,g.channel,g.scope_revision) AND cs.active
         WHERE g.team_id=$1 AND g.generation=$2 AND g.channel=$3 AND g.writes
           AND a.oauth_actor IS NULL",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_all(&app.db)
    .await
    .unwrap_or_default();
    let mut keys = Vec::new();
    for (approval, key_id, sealed, connection) in rows {
        let Ok(snapshot) = open_snapshot(app, approval, key_id.as_deref(), sealed.as_deref())
        else {
            continue;
        };
        if snapshot.connection != connection {
            continue;
        }
        keys.extend(
            snapshot
                .tools
                .iter()
                .filter(|entry| entry.access == "write")
                .map(|entry| write_key(approval, &entry.tool.name)),
        );
    }
    keys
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
    // Every connection whose data reached the answer must still be shared.
    // This includes an answer that ends in a write proposal, or the result
    // of a confirmed one, so only the database's checks apply here.
    for id in used {
        let pin = pinned(app, job, id, false)
            .await?
            .context("native MCP access was revoked")?;
        // The worker has separately verified the base channel authorization
        // before delivering; only recheck the additional native network grant.
        network(app, job, &pin.endpoint)
            .await
            .context("native MCP delivery network policy changed")?;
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
