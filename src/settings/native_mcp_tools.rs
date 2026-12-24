//! The saved tool list of each native MCP connection. Every tool a server
//! lists is on by default and sorted into read or write by the server's own
//! annotations. An admin can change or remove single tools. Hoot refreshes
//! the list by itself. No channel authorization is created here.
use std::collections::BTreeMap;

use anyhow::{Context, Result as Fallible, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Body, native_mcp, parse};
use crate::{
    ApiError, App,
    agent::plugin::{native_tool_reviewable, native_tool_usable},
    audit, auth,
    broker::mcp::{
        catalog_review::{self, Tool},
        native_discovery::CatalogPreview,
        native_policy::NativePolicy,
        tool_name,
    },
};

type Private = Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError>;

const FIELD: &str = "native_mcp_catalog/v1";
/// The column check allows the sealing overhead on top.
const MAX_SEALED: usize = 2_600_000;
/// Removed tools may stay named after the server stops listing them.
const MAX_SETTINGS: usize = 1024;
/// How old a list may be before a run that uses it has it refreshed.
const FRESH_SECONDS: i32 = 15 * 60;
/// Pause between refreshes after a call found that the list was outdated.
const RETRY_SECONDS: i32 = 30;

pub(super) fn routes() -> Router<App> {
    Router::new().route(
        "/api/apps/mcp-connections/{id}/tools",
        get(show)
            .post(edit)
            .layer(DefaultBodyLimit::max(160 * 1024)),
    )
}

fn private(body: Value) -> Private {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

fn changed() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "The MCP connection or its tools changed. Refresh and try again.",
    )
}

/// An admin's choice for one tool. A tool without one follows the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Setting {
    Read,
    Write,
    /// A write that runs without asking wherever writes are on.
    Always,
    Off,
}

/// What a run may do with a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Access {
    Read,
    Write,
    Always,
    Off,
}

fn access(tool: &Tool, setting: Option<Setting>) -> Access {
    match setting {
        Some(Setting::Read) => Access::Read,
        Some(Setting::Write) => Access::Write,
        Some(Setting::Always) => Access::Always,
        Some(Setting::Off) => Access::Off,
        None if tool.hint() == "read_only" => Access::Read,
        None => Access::Write,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) tool: Tool,
    access: Access,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) reviewed: bool,
}

impl Entry {
    pub(super) fn access(&self) -> Access {
        if self.access == Access::Off
            || self.reviewed
            || native_tool_usable(&self.tool.input_schema)
        {
            self.access
        } else {
            Access::Off
        }
    }

    /// The server says this write can destroy data and no admin decided
    /// otherwise, so it asks even where writes are allowed.
    pub(super) fn destructive(&self) -> bool {
        self.access == Access::Write && self.tool.hint() == "destructive"
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub(super) connection: Uuid,
    pub(super) revision: i64,
    pub(super) endpoint: String,
    pub(super) credential_instance: String,
    pub(super) fingerprint: String,
    pub(super) tools: Vec<Entry>,
    /// Absent in a list saved when admins still selected tools by hand.
    #[serde(default)]
    settings: Option<BTreeMap<String, Setting>>,
    // Lists sealed before connection policies existed have none.
    #[serde(default)]
    pub(super) policy: NativePolicy,
}

impl Snapshot {
    pub(super) fn reads(&self) -> usize {
        self.tools
            .iter()
            .filter(|entry| entry.access == Access::Read)
            .count()
    }

    /// The one entry of this exact name.
    pub(super) fn entry(&self, name: &str) -> Option<&Entry> {
        let mut found = self.tools.iter().filter(|entry| entry.tool.name == name);
        let entry = found.next()?;
        found.next().is_none().then_some(entry)
    }

    /// The choices to keep when `live` replaces the list. A list from the
    /// time of manual selection only named the chosen tools. Hoot cannot tell
    /// which of the others were left out on purpose, so those start as off.
    fn carried(&self, live: &[Tool]) -> BTreeMap<String, Setting> {
        if let Some(settings) = &self.settings {
            return settings.clone();
        }
        live.iter()
            .filter_map(|tool| match self.entry(&tool.name) {
                None => Some((tool.name.clone(), Setting::Off)),
                Some(entry) if entry.access == Access::Read && tool.hint() != "read_only" => {
                    Some((tool.name.clone(), Setting::Read))
                }
                Some(_) => None,
            })
            .collect()
    }

    fn sort(&mut self) {
        let settings = self.settings.get_or_insert_default();
        for entry in &mut self.tools {
            entry.access = access(&entry.tool, settings.get(&entry.tool.name).copied());
            entry.access = entry.access();
        }
    }

    fn public(&self, id: Uuid) -> Value {
        let settings = self.settings.as_ref();
        let tools: Vec<Value> = self
            .tools
            .iter()
            .map(|entry| {
                let portable = native_tool_usable(&entry.tool.input_schema);
                let review = (!portable && native_tool_reviewable(&entry.tool.input_schema))
                    .then(|| entry.tool.pin());
                let enabled = portable || entry.reviewed;
                let mut tool = json!({
                    "name":entry.tool.name,
                    "description":entry.tool.description.chars().take(700).collect::<String>(),
                    "hint":entry.tool.hint(),
                    // Hoot never offers a tool whose input it cannot check.
                    "usable":portable || review.is_some(),
                    "access":if enabled {entry.access} else {Access::Off},
                    "setting":if enabled {settings.and_then(|all| all.get(&entry.tool.name))} else {None},
                });
                if let Some(pin) = review {
                    tool["review"] = Value::String(pin);
                }
                tool
            })
            .collect();
        json!({"id":id,"revision":self.revision,"tools":tools,"policy":self.policy})
    }
}

pub(super) fn open(
    app: &App,
    id: Uuid,
    key_id: Option<&str>,
    sealed: Option<&[u8]>,
) -> Fallible<Snapshot> {
    let bytes = crate::visuals::open(
        &app.config,
        key_id.context("tool list key unavailable")?,
        id,
        FIELD,
        sealed
            .filter(|bytes| bytes.len() <= MAX_SEALED)
            .context("tool list unavailable")?,
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn seal(app: &App, id: Uuid, snapshot: &Snapshot) -> Result<Vec<u8>, ApiError> {
    let bytes = serde_json::to_vec(snapshot).map_err(anyhow::Error::from)?;
    if bytes.len() + 64 > MAX_SEALED {
        return Err(ApiError::bad("This server's tool list is too large."));
    }
    Ok(crate::visuals::seal(&app.config, id, FIELD, &bytes)?)
}

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub(super) struct Binding {
    pub(super) endpoint: String,
    pub(super) instance: String,
    preview_actor: String,
}

/// Caller checks who asks in the same transaction. Only an OAuth grant's
/// authenticated actor can see its tools; Hoot itself passes no actor.
pub(super) async fn binding(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    app: &App,
    actor: &str,
    id: Uuid,
    revision: i64,
) -> Result<Binding, ApiError> {
    sqlx::query_as(
        "SELECT endpoint,credential_instance AS instance,COALESCE(oauth_actor,'') AS preview_actor
         FROM native_mcp_catalog_current_connections
         WHERE team_id=$1 AND generation=$2 AND id=$3 AND revision=$4
           AND (oauth_actor IS NULL OR oauth_actor=$5)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .bind(revision)
    .bind(actor)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(changed)
}

impl Binding {
    pub(super) fn fingerprint(
        &self,
        app: &App,
        id: Uuid,
        revision: i64,
        tools: &[Tool],
    ) -> anyhow::Result<String> {
        catalog_review::fingerprint(
            tools,
            &json!({
                "native_catalog":"v1",
                "workspace":app.config.team_id,
                "generation":app.config.generation,
                "connection":id,
                "revision":revision,
                "endpoint":self.endpoint,
                "credential_instance":self.instance
            }),
        )
    }
}

/// Save the tools a server listed. Choices and the connection policy of the
/// earlier list stay, and so do the channels that share the connection.
pub(super) async fn store(
    app: &App,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    connection: Uuid,
    revision: i64,
    pin: &Binding,
    actor: &str,
    preview: CatalogPreview,
) -> Result<(), ApiError> {
    if preview.tools.is_empty() {
        return Ok(());
    }
    let earlier: Option<(Uuid, String, Vec<u8>)> = sqlx::query_as(
        "SELECT id,key_id,snapshot FROM native_mcp_catalog_approvals
         WHERE team_id=$1 AND generation=$2 AND connection_id=$3 AND preview_actor=$4 FOR UPDATE",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(connection)
    .bind(&pin.preview_actor)
    .fetch_optional(&mut **tx)
    .await?;
    let (id, settings, old) = match &earlier {
        Some((id, key_id, sealed)) => {
            // Never replace choices that cannot be read: a removed tool would
            // silently come back.
            let old = open(app, *id, Some(key_id), Some(sealed)).map_err(|_| {
                ApiError::bad(
                    "The saved tool settings cannot be read. Disconnect this server and add it again.",
                )
            })?;
            (*id, old.carried(&preview.tools), Some(old))
        }
        None => (Uuid::new_v4(), BTreeMap::new(), None),
    };
    let mut snapshot = Snapshot {
        connection,
        revision,
        endpoint: pin.endpoint.clone(),
        credential_instance: pin.instance.clone(),
        fingerprint: preview.fingerprint,
        tools: preview
            .tools
            .into_iter()
            .map(|tool| {
                let reviewed = old
                    .as_ref()
                    .filter(|old| {
                        old.revision == revision && old.credential_instance == pin.instance
                    })
                    .and_then(|old| old.entry(&tool.name))
                    .is_some_and(|entry| entry.reviewed && entry.tool.pin() == tool.pin());
                Entry {
                    tool,
                    access: Access::Off,
                    reviewed,
                }
            })
            .collect(),
        settings: Some(settings),
        policy: old.map_or_else(NativePolicy::default, |old| old.policy),
    };
    snapshot.sort();
    let sealed = seal(app, id, &snapshot)?;
    sqlx::query(
        "INSERT INTO native_mcp_catalog_approvals
          (id,team_id,generation,connection_id,revision,endpoint,credential_instance,
           fingerprint,tool_count,read_count,actor,key_id,snapshot,preview_actor)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
         ON CONFLICT(team_id,generation,connection_id,preview_actor) DO UPDATE SET
           revision=EXCLUDED.revision,endpoint=EXCLUDED.endpoint,
           credential_instance=EXCLUDED.credential_instance,fingerprint=EXCLUDED.fingerprint,
           tool_count=EXCLUDED.tool_count,read_count=EXCLUDED.read_count,
           key_id=EXCLUDED.key_id,snapshot=EXCLUDED.snapshot,checked_at=now()
         WHERE native_mcp_catalog_approvals.id=EXCLUDED.id",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(connection)
    .bind(revision)
    .bind(&pin.endpoint)
    .bind(&pin.instance)
    .bind(&snapshot.fingerprint)
    .bind(snapshot.tools.len() as i32)
    .bind(snapshot.reads() as i32)
    .bind(actor)
    .bind(&app.config.key_id)
    .bind(sealed)
    .bind(&pin.preview_actor)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The row of a connection's current list, for the admin who may see it.
async fn row(
    db: &mut sqlx::PgConnection,
    app: &App,
    actor: &str,
    connection: Uuid,
    lock: bool,
) -> Result<Option<(Uuid, Snapshot)>, ApiError> {
    let row: Option<(Uuid, String, Vec<u8>)> = sqlx::query_as(if lock {
        "SELECT a.id,a.key_id,a.snapshot FROM native_mcp_catalog_approvals a
         WHERE a.team_id=$1 AND a.generation=$2 AND a.connection_id=$3
           AND a.id IN (SELECT id FROM native_mcp_catalog_current_approvals
                        WHERE oauth_actor IS NULL OR oauth_actor=$4)
         FOR UPDATE"
    } else {
        "SELECT id,key_id,snapshot FROM native_mcp_catalog_current_approvals
         WHERE team_id=$1 AND generation=$2 AND connection_id=$3
           AND (oauth_actor IS NULL OR oauth_actor=$4)"
    })
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(connection)
    .bind(actor)
    .fetch_optional(db)
    .await?;
    Ok(match row {
        Some((id, key_id, sealed)) => Some((id, open(app, id, Some(&key_id), Some(&sealed))?)),
        None => None,
    })
}

async fn show(State(app): State<App>, Path(id): Path<Uuid>, headers: HeaderMap) -> Private {
    let actor = auth::require(&app, &headers, false).await?;
    let mut db = app.db.acquire().await?;
    let list = row(&mut db, &app, &actor.actor, id, false).await?;
    private(json!({"list":list.map(|(id, list)| list.public(id))}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: Uuid,
    /// One tool's new setting.
    #[serde(default)]
    tool: Option<ToolEdit>,
    // Parsed separately so a malformed policy gets a specific error.
    #[serde(default)]
    policy: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolEdit {
    name: String,
    /// Null follows the server's annotation again.
    setting: Option<Setting>,
    review: Option<String>,
}

fn review_tool(entry: &mut Entry, edit: &ToolEdit) -> Result<(), ApiError> {
    if edit.setting.is_none() || edit.setting == Some(Setting::Off) {
        entry.reviewed = false;
        return Ok(());
    }
    if native_tool_usable(&entry.tool.input_schema) {
        if edit.review.is_some() {
            return Err(changed());
        }
        entry.reviewed = false;
        return Ok(());
    }
    if edit.review.as_deref() != Some(entry.tool.pin().as_str()) {
        return Err(changed());
    }
    let mode = if entry.tool.hint() == "read_only" {
        Setting::Read
    } else {
        Setting::Write
    };
    if edit.setting != Some(mode) || !native_tool_reviewable(&entry.tool.input_schema) {
        return Err(ApiError::bad("Choose the tool's reviewed access mode."));
    }
    entry.reviewed = true;
    Ok(())
}

async fn edit(
    State(app): State<App>,
    Path(connection): Path<Uuid>,
    headers: HeaderMap,
    body: Body<Edit>,
) -> Private {
    let actor = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    if request.tool.is_some() == request.policy.is_some() {
        return Err(ApiError::bad("Change one tool or the connection policy."));
    }
    let policy: Option<NativePolicy> = request
        .policy
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| {
            ApiError::bad(
                "The connection policy has an unknown field or a value of the wrong type.",
            )
        })?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &actor).await?;
    let (id, mut list) = row(&mut tx, &app, &actor.actor, connection, true)
        .await?
        .filter(|(id, _)| *id == request.id)
        .ok_or_else(changed)?;
    let mut settings = match list.settings.take() {
        Some(settings) => settings,
        None => {
            let live: Vec<Tool> = list.tools.iter().map(|entry| entry.tool.clone()).collect();
            list.carried(&live)
        }
    };
    if let Some(edit) = request.tool {
        let entry = list
            .tools
            .iter_mut()
            .find(|entry| entry.tool.name == edit.name)
            .filter(|_| tool_name(&edit.name))
            .ok_or_else(changed)?;
        review_tool(entry, &edit)?;
        match edit.setting {
            Some(setting) => settings.insert(edit.name, setting),
            None => settings.remove(&edit.name),
        };
        if settings.len() > MAX_SETTINGS {
            return Err(ApiError::bad("This connection has too many tool settings."));
        }
    }
    list.settings = Some(settings);
    list.sort();
    if let Some(policy) = policy {
        let names = |read: bool| {
            list.tools
                .iter()
                .filter(move |entry| (entry.access == Access::Read) == read)
                .map(|entry| entry.tool.name.as_str())
        };
        policy
            .validate(names(true), names(false))
            .map_err(ApiError::bad)?;
        list.policy = policy;
    }
    let sealed = seal(&app, id, &list)?;
    sqlx::query(
        "UPDATE native_mcp_catalog_approvals SET read_count=$2,key_id=$3,snapshot=$4 WHERE id=$1",
    )
    .bind(id)
    .bind(list.reads() as i32)
    .bind(&app.config.key_id)
    .bind(sealed)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        &app.config.team_id,
        &actor.actor,
        "native_mcp.tools_changed",
    )
    .await?;
    tx.commit().await?;
    private(json!({"list":list.public(id)}))
}

/// Refresh a list in the background when it is due. The current run keeps
/// the list it has.
pub(super) fn refresh_due(app: &App, list: Uuid) {
    refresh_after(app, list, FRESH_SECONDS);
}

/// A call found that the server no longer offers what the list says.
pub(super) fn refresh_outdated(app: &App, list: Uuid) {
    refresh_after(app, list, RETRY_SECONDS);
}

fn refresh_after(app: &App, list: Uuid, seconds: i32) {
    let app = app.clone();
    tokio::spawn(async move {
        let outcome = match refresh(&app, list, seconds).await {
            Ok(false) => return,
            Ok(true) => "refreshed",
            Err(_) => "failed",
        };
        tracing::info!(
            event = "native_mcp.tools",
            outcome,
            list = %list,
            "native MCP tool list"
        );
    });
}

/// Whether this call was the one that refreshed. Only shared connections
/// have a list that Hoot may refresh by itself.
pub(super) async fn refresh(app: &App, list: Uuid, seconds: i32) -> Fallible<bool> {
    let due: Option<(Uuid, i64)> = sqlx::query_as(
        "UPDATE native_mcp_catalog_approvals SET checked_at=now()
         WHERE id=$1 AND team_id=$2 AND generation=$3 AND preview_actor=''
           AND checked_at<=now()-make_interval(secs=>$4)
         RETURNING connection_id,revision",
    )
    .bind(list)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(f64::from(seconds))
    .fetch_optional(&app.db)
    .await?;
    let Some((connection, revision)) = due else {
        return Ok(false);
    };
    let by = native_mcp::By::Hoot;
    let failed = |_| anyhow::anyhow!("MCP tools could not be refreshed");
    let (preview, pin) = native_mcp::fetch_preview(app.clone(), by.clone(), connection, revision)
        .await
        .map_err(failed)?;
    let mut tx = app.db.begin().await?;
    by.check(&mut tx, app).await.map_err(failed)?;
    let now = binding(&mut tx, app, by.actor(), connection, revision)
        .await
        .map_err(failed)?;
    ensure!(now == pin, "MCP connection changed");
    store(
        app,
        &mut tx,
        connection,
        revision,
        &pin,
        by.actor(),
        preview,
    )
    .await
    .map_err(failed)?;
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixtures, web};
    use axum::{
        body::{Body as RouterBody, to_bytes},
        http::Request,
    };
    use sqlx::PgPool;
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn request(
        app: &App,
        actor: &str,
        path: &str,
        method: &str,
        payload: Option<Value>,
        csrf: bool,
    ) -> anyhow::Result<axum::response::Response> {
        let (cookie, token) = auth::fixture_session(app, actor).await?;
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, &app.config.public_url)
            .header(header::CONTENT_TYPE, "application/json");
        if csrf {
            request = request.header("x-csrf-token", token);
        }
        let body = payload.map_or_else(RouterBody::empty, |value| {
            RouterBody::from(value.to_string())
        });
        Ok(web::router(app.clone())
            .oneshot(request.body(body)?)
            .await?)
    }

    #[test]
    fn reviewable_mcp_tools_require_the_current_definition_and_access_mode() {
        let tool: Tool = serde_json::from_value(json!({
            "name":"UpdateIssue",
            "description":"Update a Linear issue",
            "input_schema":{"type":"object","properties":{
                "issue":{"type":"object","required":["id"],"properties":{
                    "id":{"type":"string","pattern":"^[0-9a-f-]{36}$"}
                }},
                "fields":{"type":"object","propertyNames":{"type":"string"},
                          "additionalProperties":{"type":"string"}}
            },"required":["issue"]}
        }))
        .unwrap();
        let mut entry = Entry {
            tool,
            access: Access::Write,
            reviewed: false,
        };
        assert_eq!(entry.access(), Access::Off);
        let mut edit = ToolEdit {
            name: "UpdateIssue".into(),
            setting: Some(Setting::Write),
            review: None,
        };
        assert!(review_tool(&mut entry, &edit).is_err());
        edit.review = Some(entry.tool.pin());
        edit.setting = Some(Setting::Read);
        assert!(review_tool(&mut entry, &edit).is_err());
        edit.setting = Some(Setting::Write);
        review_tool(&mut entry, &edit).unwrap();
        assert_eq!(entry.access(), Access::Write);
        assert!(crate::agent::plugin::valid_native_tool_args(
            &entry.tool.input_schema,
            &json!({"issue":{"id":"d63b2f39-2c45-40ff-a20a-70d1d4821234"},"fields":{"title":"Draft"}}),
        ));
        assert!(!crate::agent::plugin::valid_native_tool_args(
            &entry.tool.input_schema,
            &json!({"issue":{"id":"d63b2f39-2c45-40ff-a20a-70d1d4821234"},"fields":{"title":false}}),
        ));
        edit.setting = Some(Setting::Off);
        review_tool(&mut entry, &edit).unwrap();
        assert_eq!(entry.access(), Access::Off);
        entry.tool.input_schema["required"] = json!(["issue", "fields"]);
        edit.setting = Some(Setting::Write);
        assert!(review_tool(&mut entry, &edit).is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_mcp_tools_are_listed_sorted_and_changed_by_an_admin(
        db: PgPool,
    ) -> anyhow::Result<()> {
        use axum::{http::Method, response::IntoResponse, routing::any};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let mut app = fixtures::app(db.clone()).await;
        let claimed = request(&app, "U1", "/api/claim", "POST", Some(json!({})), true).await?;
        assert_eq!(claimed.status(), StatusCode::NO_CONTENT);

        // Synthetic network peer. The route still resolves the saved exact
        // HTTPS settings, workspace egress and credentials for every frame.
        let drift = Arc::new(AtomicBool::new(false));
        let upstream_denies = Arc::new(AtomicBool::new(false));
        let server_denies = upstream_denies.clone();
        let page_reads = Arc::new(AtomicUsize::new(0));
        let empty = Arc::new(AtomicBool::new(false));
        let server_empty = empty.clone();
        let server_drift = drift.clone();
        let server_reads = page_reads.clone();
        let peer = Router::new().route(
            "/mcp",
            any(move |method: Method, headers: HeaderMap, body: axum::body::Bytes| {
                let empty = server_empty.clone();
                let drift = server_drift.clone();
                let denies = server_denies.clone();
                let page_reads = server_reads.clone();
                async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-native-secret");
                    if denies.load(Ordering::SeqCst) {
                        return (StatusCode::UNAUTHORIZED, "synthetic private upstream text")
                            .into_response();
                    }
                    if method != Method::POST {
                        return StatusCode::METHOD_NOT_ALLOWED.into_response();
                    }
                    let rpc: Value = serde_json::from_slice(&body).unwrap();
                    let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                    match rpc["method"].as_str() {
                        Some("server/discover") => StatusCode::BAD_REQUEST.into_response(),
                        Some("initialize") => (
                            [("Mcp-Session-Id","fixture-catalog-session")],
                            Json(reply(json!({
                                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                "serverInfo":{"name":"fixture","version":"1"}
                            }))),
                        ).into_response(),
                        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
                        Some("tools/list") => {
                            assert_eq!(headers["mcp-session-id"],"fixture-catalog-session");
                            page_reads.fetch_add(1, Ordering::SeqCst);
                            if empty.load(Ordering::SeqCst) {
                                return Json(reply(json!({"tools":[]}))).into_response();
                            }
                            let read = if drift.load(Ordering::SeqCst) {"changed"} else {"get_item"};
                            Json(reply(json!({"tools":[
                                {"name":read,"description":"Lookup item","inputSchema":{"type":"object","additionalProperties":false}},
                                {"name":"write_item","description":"Not a read","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}
                            ]}))).into_response()
                        }
                        other => panic!("unexpected remote catalog request {other:?}"),
                    }
                }
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let fixture = format!("http://{}/mcp", socket.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(socket, peer).await.unwrap() });
        Arc::get_mut(&mut app.setup)
            .expect("unique setup fixture")
            .endpoint = Some(fixture);

        let base = "/api/apps/mcp-connections";
        let saved = request(
            &app,
            "U1",
            base,
            "POST",
            Some(json!({
                "display_name":"Native fixture", "endpoint":"https://mcp.example.com/mcp",
                "auth":{"kind":"headers","names":["authorization"]},
                "credentials":{"authorization":"Bearer fixture-native-secret"}
            })),
            true,
        )
        .await?;
        assert_eq!(saved.status(), StatusCode::OK);
        let saved: Value = serde_json::from_slice(&to_bytes(saved.into_body(), 8192).await?)?;
        let connection: Uuid = serde_json::from_value(saved["connection"]["id"].clone())?;
        let discover = format!("{base}/{connection}/discover");
        let catalog = format!("{base}/{connection}/tools");
        assert!(
            saved["connection"]["icon"].is_null(),
            "a custom endpoint is unbranded"
        );
        let listed = || async {
            let response = request(&app, "U1", base, "GET", None, false).await?;
            assert_eq!(response.status(), StatusCode::OK);
            let listed: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?)?;
            assert!(!listed.to_string().contains("fixture-native-secret"));
            Ok::<Value, anyhow::Error>(listed["connections"][0]["discovery"].clone())
        };
        assert!(listed().await?.is_null());

        let forbidden = request(&app, "U2", &catalog, "GET", None, false).await?;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        // Verify that workspace egress still gates the synthetic override.
        sqlx::query("INSERT INTO workspace_network_rules(team_id,generation,origin) VALUES ($1,$2,'https://other.example.com')")
            .bind(&app.config.team_id).bind(app.config.generation).execute(&db).await?;
        let blocked = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(blocked.status(), StatusCode::BAD_REQUEST);
        assert_eq!(page_reads.load(Ordering::SeqCst), 0);
        assert_eq!(listed().await?, "failed");
        sqlx::query("DELETE FROM workspace_network_rules WHERE team_id=$1 AND generation=$2")
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .execute(&db)
            .await?;

        upstream_denies.store(true, Ordering::SeqCst);
        let rejected = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let rejected: Value = serde_json::from_slice(&to_bytes(rejected.into_body(), 1024).await?)?;
        assert_eq!(
            rejected,
            json!({"error":"MCP tools could not be listed for this connection."})
        );
        upstream_denies.store(false, Ordering::SeqCst);

        let preview = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(preview.status(), StatusCode::OK);
        let preview: Value = serde_json::from_slice(&to_bytes(preview.into_body(), 8192).await?)?;
        assert_eq!(preview["tools"][0]["name"], "get_item");
        assert_eq!(
            preview["tools"][1]["untrusted_annotations"]["readOnlyHint"],
            true
        );

        assert_eq!(listed().await?, "tools");
        empty.store(true, Ordering::SeqCst);
        let none = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(none.status(), StatusCode::OK);
        assert_eq!(listed().await?, "empty");
        empty.store(false, Ordering::SeqCst);

        // A workspace policy revision and a rotated secret both invalidate
        // discovery status even before another remote request is attempted.
        sqlx::query("UPDATE workspace SET network_revision=network_revision+1 WHERE team_id=$1")
            .bind(&app.config.team_id)
            .execute(&db)
            .await?;
        assert!(listed().await?.is_null());
        let refreshed = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(refreshed.status(), StatusCode::OK);
        assert_eq!(listed().await?, "tools");
        let nonce: Vec<u8> =
            sqlx::query_scalar("SELECT nonce FROM native_mcp_connections WHERE id=$1")
                .bind(connection)
                .fetch_one(&db)
                .await?;
        sqlx::query(
            "UPDATE native_mcp_connections SET nonce=decode(repeat('21',24),'hex') WHERE id=$1",
        )
        .bind(connection)
        .execute(&db)
        .await?;
        assert!(listed().await?.is_null());
        // Restore the synthetic connection's original encrypted nonce for the
        // catalog approval half of this regression.
        sqlx::query("UPDATE native_mcp_connections SET nonce=$2 WHERE id=$1")
            .bind(connection)
            .bind(nonce)
            .execute(&db)
            .await?;
        // The list is there without any approval. The server marks only
        // `write_item` as read-only, and an admin can say otherwise.
        let show = || async {
            let response = request(&app, "U1", &catalog, "GET", None, false).await?;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?)?;
            Ok::<Value, anyhow::Error>(body["list"].clone())
        };
        let first = show().await?;
        assert_eq!(
            first["tools"],
            json!([
                {"name":"get_item","description":"Lookup item","hint":"none","usable":true,"access":"write","setting":null},
                {"name":"write_item","description":"Not a read","hint":"read_only","usable":true,"access":"read","setting":null}
            ])
        );
        let id = first["id"].clone();
        let change = |body: Value| {
            let mut body = body;
            body["id"] = id.clone();
            let (app, catalog) = (&app, &catalog);
            async move {
                let response = request(app, "U1", catalog, "POST", Some(body), true).await?;
                let status = response.status();
                let body: Value =
                    serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?)?;
                Ok::<_, anyhow::Error>((status, body))
            }
        };
        let before = page_reads.load(Ordering::SeqCst);
        change(json!({"tool":{"name":"get_item","setting":"read"}})).await?;
        let (status, saved) = change(json!({"tool":{"name":"write_item","setting":"off"}})).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["list"]["tools"][0]["access"], "read");
        assert_eq!(saved["list"]["tools"][1]["access"], "off");
        for (body, expected) in [
            (
                json!({"tool":{"name":"unknown","setting":"read"}}),
                StatusCode::CONFLICT,
            ),
            (json!({}), StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(change(body).await?.0, expected);
        }
        for (policy, message) in [
            (
                json!({"tools":{"*":{"arguments":[{"pointer":"/id","oneOf":["a"]}]}}}),
                "The connection policy has an unknown field or a value of the wrong type.",
            ),
            (
                json!({"tools":{"*":{"result":{"max_text_bytes":40000}}}}),
                "max_text_bytes must be between 1024 and 30000.",
            ),
            (
                json!({"tools":{"write_item":{"result":{"reject_binary":true}}}}),
                "A write tool's policy entry cannot have a result rule.",
            ),
            (
                json!({"tools":{"unlisted_item":{}}}),
                "Connection policy entries must be \"*\" or a listed tool.",
            ),
        ] {
            let (status, body) = change(json!({ "policy": policy })).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body, json!({ "error": message }));
        }
        let (status, saved) = change(json!({"policy":{"tools":{
            "*":{"result":{"max_text_bytes":4096,"reject_binary":true}},
            "get_item":{"arguments":[{"pointer":"/id","one_of":["a","b"]}]}
        }}}))
        .await?;
        assert_eq!(status, StatusCode::OK);
        let policy = json!({"tools":{
            "*":{"arguments":[],"result":{"drop":[],"max_text_bytes":4096,"reject_binary":true}},
            "get_item":{"arguments":[{"pointer":"/id","required":false,"one_of":["a","b"],"deny":[]}],"result":null}
        }});
        assert_eq!(saved["list"]["policy"], policy);
        assert_eq!(page_reads.load(Ordering::SeqCst), before, "no server call");
        let no_csrf = request(
            &app,
            "U1",
            &catalog,
            "POST",
            Some(json!({"id":id,"tool":{"name":"get_item","setting":"always"}})),
            false,
        )
        .await?;
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

        // Hoot refreshes a due list by itself, once, and keeps the choices.
        let list: Uuid = serde_json::from_value(id.clone())?;
        drift.store(true, Ordering::SeqCst);
        sqlx::query("UPDATE workspace SET active=true WHERE team_id=$1")
            .bind(&app.config.team_id)
            .execute(&db)
            .await?;
        assert!(!refresh(&app, list, FRESH_SECONDS).await?);
        sqlx::query("UPDATE native_mcp_catalog_approvals SET checked_at=now()-interval '1 hour'")
            .execute(&db)
            .await?;
        assert!(refresh(&app, list, FRESH_SECONDS).await?);
        assert!(!refresh(&app, list, FRESH_SECONDS).await?);
        let now = show().await?;
        assert_eq!(now["id"], id);
        assert_eq!(now["policy"], policy);
        assert_eq!(now["tools"][0]["name"], "changed");
        assert_eq!(now["tools"][0]["access"], "write");
        assert_eq!(now["tools"][1]["access"], "off");
        // An empty answer never clears the list.
        empty.store(true, Ordering::SeqCst);
        assert!(refresh(&app, list, 0).await?);
        assert_eq!(show().await?["tools"], now["tools"]);
        empty.store(false, Ordering::SeqCst);
        drift.store(false, Ordering::SeqCst);

        // A list from the time of manual selection: a tool that was left out
        // stays off, and a hand-marked read stays a read.
        let legacy = json!({
            "connection":connection,"revision":1,"endpoint":"https://mcp.example.com/mcp",
            "credential_instance":"old","fingerprint":"0".repeat(64),
            "tools":[{"tool":{"name":"get_item","description":"","input_schema":{"type":"object"}},"access":"read"}],
            "policy":{"tools":{}}
        });
        let sealed = crate::visuals::seal(&app.config, list, FIELD, legacy.to_string().as_bytes())?;
        sqlx::query("UPDATE native_mcp_catalog_approvals SET snapshot=$2 WHERE id=$1")
            .bind(list)
            .bind(sealed)
            .execute(&db)
            .await?;
        assert!(refresh(&app, list, 0).await?);
        let migrated = show().await?;
        assert_eq!(migrated["tools"][0]["access"], "read");
        assert_eq!(migrated["tools"][1]["access"], "off");
        let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM native_mcp_channel_reads")
            .fetch_one(&db)
            .await?;
        assert_eq!(grants, 0, "listing shares nothing");
        let native_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM native_mcp_connections WHERE id=$1")
                .bind(connection)
                .fetch_one(&db)
                .await?;
        assert_eq!(native_count, 1);
        server.abort();
        Ok(())
    }
}
