//! Review-only Apps routes for one saved, admin-reviewed MCP connection.
//! Capability discovery here cannot grant tools or load remote instructions.
use super::{Body, Error, Response, manifest::AuthKind, parse, store, who};
use crate::broker::mcp::{
    catalog_review, reads, skill_host,
    skill_review::{Installation, Review, uri_name},
};
use crate::{ApiError, App, auth, broker::Guard as _, mcp_skill_store as skills};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    schema_revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    schema_revision: String,
    uri: String,
}

#[derive(Clone, PartialEq)]
struct Saved {
    installation: Installation,
    digest: String,
    schema: String,
    settings_revision: i64,
    credential_revision: i64,
    settings_instance: String,
    credential_instance: String,
}

struct Guard {
    app: App,
    saved: Saved,
    actor: Arc<auth::Session>,
}

impl Guard {
    async fn current(app: &App, plugin: &str, expected_schema: &str) -> Result<Saved> {
        let row: (i64, String, i64, i64, String, String, String, String) = sqlx::query_as(
            "SELECT i.revision,i.digest,s.revision,c.revision,s.schema_revision,s.auth_choice,
                    extract(epoch FROM s.updated_at)::text,c.instance
             FROM plugin_installations i JOIN workspace w USING(team_id)
             JOIN plugin_settings s USING(team_id,plugin_id)
             JOIN LATERAL (
                 SELECT min(p.revision) AS revision,
                        encode(sha256(convert_to(jsonb_agg(jsonb_build_array(p.field_name,p.key_id,encode(p.nonce,'hex'))
                          ORDER BY p.field_name)::text,'UTF8')),'hex') AS instance
                 FROM plugin_credentials p
                 WHERE p.team_id=s.team_id AND p.plugin_id=s.plugin_id AND p.connection_id=s.connection_id
                 HAVING min(p.revision)=max(p.revision)
             ) c ON true
             WHERE i.team_id=$1 AND w.generation=$2 AND i.plugin_id=$3 AND i.state='enabled'
             AND s.connection_id='shared' AND s.auth_choice IS NOT NULL",
        ).bind(&app.config.team_id).bind(app.config.generation).bind(plugin)
            .fetch_one(&app.db).await?;
        ensure!(
            row.4 == expected_schema && row.5 == plugin,
            "saved MCP connection changed"
        );
        Ok(Saved {
            installation: Installation {
                workspace: app.config.team_id.clone(),
                generation: app.config.generation,
                plugin: plugin.into(),
                connection: "shared".into(),
                revision: row.0,
            },
            digest: row.1,
            settings_revision: row.2,
            credential_revision: row.3,
            schema: row.4,
            settings_instance: row.6,
            credential_instance: row.7,
        })
    }
}

#[async_trait::async_trait]
impl crate::broker::Guard for Guard {
    async fn check(&self) -> Result<()> {
        let mut tx = self.app.db.begin().await?;
        auth::check_write(&mut tx, &self.actor)
            .await
            .map_err(|_| anyhow::anyhow!("MCP review is no longer authorized"))?;
        tx.commit().await?;
        let actual = Self::current(
            &self.app,
            &self.saved.installation.plugin,
            &self.saved.schema,
        )
        .await?;
        ensure!(self.saved == actual, "MCP installation changed");
        Ok(())
    }
}

pub(super) async fn annotate(app: &App, response: &mut Value) -> Result<(), ApiError> {
    let Some(entries) = response["plugins"].as_array_mut() else {
        return Ok(());
    };
    let view = crate::registry::load(app, None).await?;
    for entry in entries {
        let id = entry["setup"]["id"].as_str().unwrap_or_default();
        if let Some(installed) = view.installed.get(id)
            && skill_host::available(&installed.access, id)
            && view
                .setup
                .entry(id)
                .and_then(|setup| setup.choice(id))
                .is_some_and(|auth| auth.kind == AuthKind::ApiKey)
        {
            entry["mcp_skill_preview"] = json!(true);
            entry["mcp_tool_preview"] = json!(true);
        }
    }
    Ok(())
}

async fn transport(
    app: &App,
    actor: Arc<auth::Session>,
    plugin: &str,
    revision: &str,
) -> Result<(skill_host::Client, Saved)> {
    let found = crate::registry::load(app, None).await?;
    let installed = found.installed.get(plugin).context("inactive MCP plugin")?;
    let entry = found.setup.entry(plugin).context("invalid MCP settings")?;
    ensure!(
        entry.revision == revision
            && entry
                .choice(plugin)
                .is_some_and(|auth| auth.kind == AuthKind::ApiKey),
        "MCP settings changed"
    );
    let saved = Guard::current(app, plugin, revision).await?;
    ensure!(
        installed.revision == saved.installation.revision && installed.digest == saved.digest,
        "MCP installation changed"
    );
    let broker = installed.broker(app, plugin, None).guarded(Guard {
        app: app.clone(),
        saved: saved.clone(),
        actor,
    });
    #[cfg(test)]
    let broker = match &app.setup.endpoint {
        Some(endpoint) => broker.with_rewrite(endpoint),
        None => broker,
    };
    let client = skill_host::Client::new(broker, plugin.into()).await?;
    Ok((client, saved))
}

async fn open(
    app: &App,
    actor: Arc<auth::Session>,
    plugin: &str,
    revision: &str,
) -> Result<(Review<skill_host::Client>, Saved)> {
    let (client, saved) = transport(app, actor, plugin, revision).await?;
    Ok((
        Review::negotiate(client, saved.installation.clone()).await?,
        saved,
    ))
}

struct Catalog {
    items: Vec<catalog_review::Tool>,
    fingerprint: String,
    endpoint: String,
    pin: Saved,
}

async fn fetch_catalog(
    app: &App,
    actor: Arc<auth::Session>,
    plugin: &str,
    revision: &str,
) -> Result<Catalog, ApiError> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (client, pin) = transport(app, actor.clone(), plugin, revision).await?;
        let endpoint = client.endpoint().to_owned();
        let items = catalog_review::list(client).await?;
        let fingerprint = catalog_review::fingerprint(
            &items,
            &json!({
                "installation": pin.installation,
                "bundle": pin.digest,
                "setup": pin.schema,
                "settings_revision": pin.settings_revision,
                "credential_revision": pin.credential_revision,
                "settings_instance": pin.settings_instance,
                "credential_instance": pin.credential_instance,
                "endpoint": endpoint,
            }),
        )?;
        Guard {
            app: app.clone(),
            saved: pin.clone(),
            actor,
        }
        .check()
        .await?;
        Ok::<_, anyhow::Error>(Catalog {
            items,
            fingerprint,
            endpoint,
            pin,
        })
    })
    .await
    .map_err(|_| Error::Unavailable)?
    .map_err(|_| Error::Unavailable.into())
}

type PrivateResponse = Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError>;

fn private(data: Value) -> PrivateResponse {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(data)))
}

pub(super) async fn catalog(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<List>,
) -> PrivateResponse {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    let catalog = fetch_catalog(&app, actor, &plugin, &request.schema_revision).await?;
    let read_list = read_list(
        &app,
        &plugin,
        &catalog.endpoint,
        catalog.items.iter().map(|tool| (tool, false)),
    );
    private(
        json!({"tools": catalog.items, "fingerprint": catalog.fingerprint, "read_list": read_list}),
    )
}

/// The per-tool read list an administrator reviews: the server's hint and
/// whether a call will run as a read or ask for confirmation first.
fn read_list<'a>(
    app: &App,
    plugin: &str,
    endpoint: &str,
    tools: impl Iterator<Item = (&'a catalog_review::Tool, bool)>,
) -> Vec<catalog_review::ReadStatus<'a>> {
    tools
        .map(|(tool, marked)| {
            let operator =
                reads::operator_read(&app.config.mcp_reads, plugin, endpoint, &tool.name);
            tool.read_status(marked, operator)
        })
        .collect()
}

const SNAPSHOT: &str = "external_mcp_tools/v1";

#[derive(Deserialize)]
struct Snapshot {
    endpoint: String,
    fingerprint: String,
    tools: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    tool: catalog_review::Tool,
    access: String,
}

#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    plugin_id: String,
    key_id: String,
    endpoint: String,
    fingerprint: String,
    tool_count: i32,
    read_count: i32,
    snapshot: Vec<u8>,
}

const STORED: &str =
    "SELECT id,plugin_id,key_id,endpoint,fingerprint,tool_count,read_count,snapshot
     FROM mcp_tool_catalog_approvals_current() WHERE team_id=$1 AND generation=$2";

impl Stored {
    fn open(&self, app: &App) -> Result<Vec<Entry>> {
        let bytes =
            crate::visuals::open(&app.config, &self.key_id, self.id, SNAPSHOT, &self.snapshot)?;
        let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        let marked = snapshot.tools.iter().filter(|e| e.access == "read");
        ensure!(
            snapshot.endpoint == self.endpoint
                && snapshot.fingerprint == self.fingerprint
                && snapshot.tools.len() == self.tool_count as usize
                && marked.count() == self.read_count as usize,
            "MCP tool approval changed"
        );
        Ok(snapshot.tools)
    }
}

/// The reads an administrator approved on each current shared connection.
/// An approval that cannot be loaded or opened grants nothing.
pub(crate) async fn reviewed_reads(app: &App) -> reads::Reviews {
    let rows: Vec<Stored> =
        match sqlx::query_as(sqlx::AssertSqlSafe(format!("{STORED} AND read_count>0")))
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .fetch_all(&app.db)
            .await
        {
            Ok(rows) => rows,
            Err(_) => {
                tracing::warn!(
                    event = "mcp_reads.review",
                    reason = "unavailable",
                    "reviewed MCP reads unavailable, remote calls ask first"
                );
                return Default::default();
            }
        };
    let mut reviews = reads::Reviews::new();
    for row in rows {
        let Ok(entries) = row.open(app) else {
            tracing::warn!(
                event = "mcp_reads.review",
                reason = "unreadable",
                "MCP tool approval could not be opened"
            );
            continue;
        };
        let reads = entries
            .into_iter()
            .filter(|entry| entry.access == "read")
            .map(|entry| (entry.tool.name.clone(), entry.tool.pin()))
            .collect();
        reviews.insert(
            row.plugin_id,
            reads::Review {
                id: row.id,
                endpoint: row.endpoint,
                reads,
            },
        );
    }
    reviews
}

/// Whether the approval a run loaded at its start still stands.
pub(crate) async fn review_current(app: &App, id: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE id=$1)",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap_or(false)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApproveTools {
    schema_revision: String,
    fingerprint: String,
    selection: catalog_review::Selection,
    #[serde(default)]
    read_only: Vec<String>,
}

fn approval(
    id: Uuid,
    fingerprint: &str,
    tools: usize,
    reads: usize,
    read_list: &[catalog_review::ReadStatus<'_>],
) -> Value {
    json!({"approval":{"id":id,"fingerprint":fingerprint,"tool_count":tools,"read_count":reads,
        "read_list":read_list}})
}

fn tools_changed() -> ApiError {
    ApiError::new(
        axum::http::StatusCode::CONFLICT,
        "The catalog or connection changed. Discover tools again.",
    )
}

pub(super) async fn tool_approval(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
) -> PrivateResponse {
    auth::require(&app, &headers, true).await?;
    let active: Option<Stored> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{STORED} AND plugin_id=$3")))
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .bind(&plugin)
            .fetch_optional(&app.db)
            .await?;
    let Some(active) = active else {
        return private(json!({"approval":null}));
    };
    // An approval this replica cannot open grants no reads, so it lists none.
    let entries = active.open(&app).unwrap_or_default();
    let read_list = read_list(
        &app,
        &plugin,
        &active.endpoint,
        entries.iter().map(|e| (&e.tool, e.access == "read")),
    );
    private(approval(
        active.id,
        &active.fingerprint,
        active.tool_count as usize,
        active.read_count as usize,
        &read_list,
    ))
}

pub(super) async fn approve_tools(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<ApproveTools>,
) -> PrivateResponse {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    if request.fingerprint.len() != 64
        || !request
            .fingerprint
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(ApiError::bad("Invalid tool catalog fingerprint."));
    }
    let Catalog {
        items,
        fingerprint,
        endpoint,
        pin,
    } = fetch_catalog(&app, actor.clone(), &plugin, &request.schema_revision).await?;
    if request.fingerprint != fingerprint {
        return Err(tools_changed());
    }
    let (reviewed, read_count) =
        catalog_review::select(&items, request.selection, request.read_only).map_err(|_| {
            ApiError::bad(
                "Choose distinct discovered tools and mark reads only from that selection.",
            )
        })?;
    if reviewed.iter().any(|entry| entry.refuted_read()) {
        return Err(ApiError::bad(
            "The server reports that a tool marked read-only can change data. Unmark it.",
        ));
    }
    let id = Uuid::new_v4();
    let snapshot = serde_json::to_vec(
        &json!({"endpoint":endpoint,"fingerprint":fingerprint,"tools":reviewed}),
    )
    .map_err(anyhow::Error::from)?;
    let ciphertext = crate::visuals::seal(&app.config, id, SNAPSHOT, &snapshot)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &actor).await?;
    sqlx::query(
        "DELETE FROM mcp_tool_catalog_approvals a
         WHERE team_id=$1 AND generation=$2 AND plugin_id=$3 AND connection_id='shared'
           AND NOT EXISTS (SELECT FROM mcp_tool_catalog_approvals_current() c WHERE c.id=a.id)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&plugin)
    .execute(&mut *tx)
    .await?;
    let created = sqlx::query(
        "INSERT INTO mcp_tool_catalog_approvals
          (id,team_id,generation,plugin_id,connection_id,install_revision,bundle_digest,
           setup_revision,settings_revision,credential_revision,endpoint,fingerprint,tool_count,
           read_count,key_id,snapshot,actor,settings_instance,credential_instance)
         VALUES ($1,$2,$3,$4,'shared',$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)
         ON CONFLICT(team_id,generation,plugin_id,connection_id) DO NOTHING",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&plugin)
    .bind(pin.installation.revision)
    .bind(&pin.digest)
    .bind(&pin.schema)
    .bind(pin.settings_revision)
    .bind(pin.credential_revision)
    .bind(&endpoint)
    .bind(&fingerprint)
    .bind(reviewed.len() as i32)
    .bind(read_count as i32)
    .bind(&app.config.key_id)
    .bind(ciphertext)
    .bind(&actor.actor)
    .bind(&pin.settings_instance)
    .bind(&pin.credential_instance)
    .execute(&mut *tx)
    .await?;
    if created.rows_affected() != 1 {
        return Err(ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "Revoke the existing tool approval before replacing it.",
        ));
    }
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE id=$1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !current {
        return Err(tools_changed());
    }
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,'mcp_tools.approved')")
        .bind(&app.config.team_id)
        .bind(&actor.actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let read_list = read_list(
        &app,
        &plugin,
        &endpoint,
        reviewed.iter().map(|entry| (entry.tool(), entry.read())),
    );
    private(approval(
        id,
        &fingerprint,
        reviewed.len(),
        read_count,
        &read_list,
    ))
}

pub(super) async fn revoke_tools(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Revoke>,
) -> PrivateResponse {
    let actor = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &actor).await?;
    let edited = sqlx::query(
        "DELETE FROM mcp_tool_catalog_approvals
         WHERE id=$1 AND team_id=$2 AND generation=$3 AND plugin_id=$4 AND connection_id='shared'",
    )
    .bind(request.id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(plugin)
    .execute(&mut *tx)
    .await?;
    if edited.rows_affected() != 1 {
        return Err(tools_changed());
    }
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,'mcp_tools.revoked')")
        .bind(&app.config.team_id)
        .bind(&actor.actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    private(json!({"approval":null}))
}

async fn read_allowed(app: &App, headers: &HeaderMap) -> Result<Arc<auth::Session>, ApiError> {
    use store::Store;
    let session = auth::require(app, headers, true).await?;
    if !store::Pg(app.clone()).allow_read(&who(&session)).await? {
        return Err(Error::Limited.into());
    }
    Ok(Arc::new(session))
}

pub(super) async fn list(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<List>,
) -> Response {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    let skills = tokio::time::timeout(Duration::from_secs(10), async {
        open(&app, actor, &plugin, &request.schema_revision)
            .await?
            .0
            .list()
            .await
    })
    .await
    .map_err(|_| Error::Unavailable)?
    .map_err(|_| Error::Unavailable)?;
    auth::require(&app, &headers, true).await?;
    Ok(Json(json!({"skills": skills})))
}

pub(super) async fn preview(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Preview>,
) -> Response {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    if uri_name(&request.uri).is_none() {
        return Err(ApiError::bad("Invalid MCP skill URI."));
    }
    let (proposal, pin) = tokio::time::timeout(Duration::from_secs(10), async {
        let (mut review, pin) = open(&app, actor, &plugin, &request.schema_revision).await?;
        Ok::<_, anyhow::Error>((
            review.preview(&request.uri, &[], &BTreeMap::new()).await?,
            pin,
        ))
    })
    .await
    .map_err(|_| Error::Unavailable)?
    .map_err(|_| Error::Unavailable)?;
    let actor = auth::require(&app, &headers, true).await?;
    let tools = crate::registry::load(&app, None)
        .await?
        .tools
        .mcp_skill_tools(&plugin);
    let receipt = skills::draft(
        &app,
        &actor,
        &proposal,
        skills::Pin {
            bundle: &pin.digest,
            setup: &pin.schema,
            settings_revision: pin.settings_revision,
            credential_revision: pin.credential_revision,
        },
    )
    .await?;
    Ok(Json(
        json!({"preview": proposal, "receipt": receipt, "read_tools": tools}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approve {
    receipt: Uuid,
    sha256: String,
    read_tool: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Revoke {
    id: Uuid,
}

pub(super) async fn approved(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
) -> Response {
    auth::require(&app, &headers, false).await?;
    Ok(Json(
        json!({"approved": skills::approved(&app, Some(&plugin)).await?}),
    ))
}

pub(super) async fn approve(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Approve>,
) -> Response {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    if request.sha256.len() != 64
        || !request
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ApiError::bad("Invalid MCP skill digest."));
    }
    let found = crate::registry::load(&app, None).await?;
    let tool = found
        .tools
        .mcp_skill_tools(&plugin)
        .into_iter()
        .find(|tool| tool.name == request.read_tool)
        .ok_or_else(|| ApiError::bad("Choose an existing reviewed MCP read tool."))?;
    skills::approve(
        &app,
        &actor,
        &plugin,
        request.receipt,
        &request.sha256,
        &tool,
    )
    .await?;
    Ok(Json(
        json!({"approved": skills::approved(&app, Some(&plugin)).await?}),
    ))
}

pub(super) async fn revoke(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Revoke>,
) -> Response {
    let actor = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    skills::revoke(&app, &actor, &plugin, request.id).await?;
    Ok(Json(
        json!({"approved": skills::approved(&app, Some(&plugin)).await?}),
    ))
}
