//! Saved native MCP connections. Saving metadata does not contact the server
//! or share it with a channel. Discovery is a guarded read-only action that
//! also saves the tool list.
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, ensure};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Body, Bundle, native_mcp_oauth, parse};
use crate::{
    ApiError, App, audit, auth,
    broker::{
        Guard,
        mcp::{
            native_discovery,
            native_draft::{AuthDraft, Draft, Validated},
        },
    },
};

const LIMIT: i64 = 64;
const STARTERS: &str = include_str!("mcp-starters.json");
static STARTER_ICONS: LazyLock<BTreeMap<String, Value>> = LazyLock::new(|| {
    let starters: Vec<Value> = serde_json::from_str(STARTERS).unwrap_or_default();
    let mut icons = BTreeMap::new();
    for starter in starters {
        let (Some(icon), Some(endpoints)) = (starter.get("icon"), starter["endpoints"].as_array())
        else {
            continue;
        };
        for endpoint in endpoints {
            if let Some(url) = endpoint["url"]
                .as_str()
                .and_then(|raw| url::Url::parse(raw).ok())
            {
                icons.insert(url.to_string(), icon.clone());
            }
        }
    }
    icons
});

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/apps/mcp-starters", get(list_starters))
        .route("/api/apps/mcp-connections", get(list).post(save))
        .route("/api/apps/mcp-connections/{id}/discover", post(discover))
        .route(
            "/api/apps/mcp-connections/{id}/disconnect",
            post(disconnect),
        )
}

type Private = Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError>;

fn private(body: Value) -> Private {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    display_name: String,
    endpoint: String,
    auth: AuthDraft,
    #[serde(default)]
    credentials: BTreeMap<String, Zeroizing<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Disconnect {
    revision: i64,
}

#[derive(sqlx::FromRow)]
struct Connection {
    id: Uuid,
    revision: i64,
    display_name: String,
    endpoint: String,
    auth: Value,
}

impl Connection {
    fn public(&self, status: &str) -> Value {
        json!({
            "id": self.id,
            "revision": self.revision,
            "display_name": self.display_name,
            "endpoint": self.endpoint,
            "auth": self.auth,
            "status": status,
            "icon": STARTER_ICONS.get(&self.endpoint)
        })
    }

    fn purpose(&self, generation: i64) -> anyhow::Result<String> {
        // Bundle separately seals the workspace, revision and key id. This
        // gives native records their own namespace and binds the endpoint,
        // path, auth names and installation generation to the ciphertext.
        credential_purpose(generation, self.id, &self.endpoint, &self.auth)
    }
}

pub(super) fn credential_purpose(
    generation: i64,
    id: Uuid,
    endpoint: &str,
    auth: &Value,
) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&(
        "native-mcp-credentials/v1",
        generation,
        id,
        endpoint,
        auth,
    ))?)
}

async fn list_starters(State(app): State<App>, headers: HeaderMap) -> Private {
    auth::require_read(&app, &headers).await?;
    let starters: Value = serde_json::from_str(STARTERS).context("invalid bundled MCP starters")?;
    private(json!({ "starters": starters }))
}

async fn list(State(app): State<App>, headers: HeaderMap) -> Private {
    let admin = auth::require_read(&app, &headers).await?;
    let rows = sqlx::query_as::<_, Connection>(
        "SELECT c.id,c.revision,c.display_name,c.endpoint,c.auth
         FROM native_mcp_connections c JOIN workspace w USING(team_id,generation)
         WHERE c.team_id=$1 AND c.generation=$2 ORDER BY c.display_name,c.id LIMIT $3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(LIMIT)
    .fetch_all(&app.db)
    .await?;
    // The live approval binding already matches the exact credential
    // instance, endpoint, generation and (for OAuth) entitled actor.
    let outcomes: BTreeMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT c.id, CASE
            WHEN d.connection_id IS NOT NULL THEN CASE
                WHEN d.tool_count IS NULL THEN 'failed'
                WHEN d.tool_count=0 THEN 'empty' ELSE 'tools' END
            ELSE CASE WHEN a.tool_count>0 THEN 'tools' ELSE 'empty' END END
         FROM native_mcp_catalog_current_connections c
         JOIN workspace w USING(team_id,generation)
         LEFT JOIN native_mcp_discovery_status d
          ON (d.team_id,d.generation,d.connection_id,d.revision,d.endpoint,d.credential_instance,d.network_revision)
           =(c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance,w.network_revision)
          AND d.preview_actor=COALESCE(c.oauth_actor,'')
         LEFT JOIN native_mcp_catalog_current_approvals a
          ON (a.team_id,a.generation,a.connection_id,a.revision,a.endpoint,a.credential_instance)
           =(c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance)
          AND w.network_revision=1
         WHERE c.team_id=$1 AND c.generation=$2 AND (c.oauth_actor IS NULL OR c.oauth_actor=$3)
           AND (d.connection_id IS NOT NULL OR a.connection_id IS NOT NULL)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&admin.actor)
    .fetch_all(&app.db)
    .await?
    .into_iter()
    .collect();
    let mut connections = Vec::with_capacity(rows.len());
    for row in rows {
        let stored: AuthDraft =
            serde_json::from_value(row.auth.clone()).map_err(anyhow::Error::from)?;
        let status = match stored {
            AuthDraft::OauthApp { app_id } => {
                if native_mcp_oauth::oauth_authorized(
                    &app,
                    &admin,
                    row.id,
                    row.revision,
                    &row.endpoint,
                    app_id,
                )
                .await?
                {
                    "authorized"
                } else {
                    "needs_authorization"
                }
            }
            _ => "saved",
        };
        let mut value = row.public(status);
        if status != "needs_authorization"
            && let Some(outcome) = outcomes.get(&row.id)
        {
            value["discovery"] = json!(outcome);
        }
        connections.push(value);
    }
    private(json!({"connections":connections}))
}

async fn save(State(app): State<App>, headers: HeaderMap, body: Body<Save>) -> Private {
    let admin = auth::require(&app, &headers, true).await?;
    let input = parse(body)?;
    let draft = Draft {
        display_name: input.display_name,
        endpoint: input.endpoint,
        auth: input.auth,
    };
    let validated = draft
        .validate()
        .map_err(|_| ApiError::bad("Invalid MCP server settings."))?;
    let credentials = canonical_credentials(input.credentials)?;
    let metadata = serde_json::to_value(validated.auth()).map_err(anyhow::Error::from)?;
    let oauth_app_id = match validated.auth() {
        AuthDraft::OauthApp { app_id } => {
            if !credentials.is_empty() {
                return Err(ApiError::bad(
                    "Do not submit header credentials for an OAuth connection.",
                ));
            }
            Some(*app_id)
        }
        _ => {
            validated.headers(&credentials).map_err(|_| {
                ApiError::bad("Enter values for exactly the configured MCP headers.")
            })?;
            None
        }
    };
    let row = Connection {
        id: Uuid::new_v4(),
        revision: 1,
        display_name: validated.display_name().to_owned(),
        endpoint: validated.endpoint().to_string(),
        auth: metadata,
    };
    let bundle = if credentials.is_empty() {
        None
    } else {
        let plaintext =
            Zeroizing::new(serde_json::to_string(&credentials).map_err(anyhow::Error::from)?);
        Some(Bundle::seal(
            &app.config,
            "native_mcp",
            row.revision,
            &row.purpose(app.config.generation)?,
            &plaintext,
        )?)
    };
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    if let Some(app_id) = oauth_app_id {
        native_mcp_oauth::check_binding(&mut tx, &app, app_id, &row.endpoint).await?;
    }
    // check_write serializes on the workspace; two concurrent saves cannot
    // jointly exceed the scoped connection cap.
    let accepted = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth,key_id,nonce,ciphertext)
         SELECT w.team_id,w.generation,$3,$4,$5,$6,$7,$8,$9,$10 FROM workspace w
         WHERE w.team_id=$1 AND w.generation=$2
           AND (SELECT count(*) FROM native_mcp_connections c
                WHERE c.team_id=w.team_id AND c.generation=w.generation) < $11
         RETURNING id",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(row.id)
    .bind(row.revision)
    .bind(&row.display_name)
    .bind(&row.endpoint)
    .bind(&row.auth)
    .bind(bundle.as_ref().map(|b| b.key_id.as_str()))
    .bind(bundle.as_ref().map(|b| b.nonce.as_slice()))
    .bind(bundle.as_ref().map(|b| b.ciphertext.as_slice()))
    .bind(LIMIT)
    .fetch_optional(&mut *tx)
    .await?;
    if accepted.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Cannot save another MCP connection in this workspace.",
        ));
    }
    audit(
        &mut tx,
        &app.config.team_id,
        &admin.actor,
        "native_mcp.saved",
    )
    .await?;
    tx.commit().await?;
    let status = if oauth_app_id.is_some() {
        "needs_authorization"
    } else {
        "saved"
    };
    private(json!({"connection":row.public(status)}))
}

type Credentials = BTreeMap<String, Zeroizing<String>>;

fn canonical_credentials(values: Credentials) -> Result<Credentials, ApiError> {
    let mut canonical = BTreeMap::new();
    for (name, value) in values {
        if canonical.insert(name.to_ascii_lowercase(), value).is_some() {
            return Err(ApiError::bad("MCP header names must be unique."));
        }
    }
    Ok(canonical)
}

async fn disconnect(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Body<Disconnect>,
) -> Private {
    let admin = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    let removed = sqlx::query_scalar::<_, Uuid>(
        "DELETE FROM native_mcp_connections
         WHERE team_id=$1 AND generation=$2 AND id=$3 AND revision=$4 RETURNING id",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .bind(request.revision)
    .fetch_optional(&mut *tx)
    .await?;
    if removed.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "MCP connection changed. Refresh and try again.",
        ));
    }
    audit(
        &mut tx,
        &app.config.team_id,
        &admin.actor,
        "native_mcp.disconnected",
    )
    .await?;
    tx.commit().await?;
    private(json!({"disconnected":true}))
}

#[derive(sqlx::FromRow)]
struct Stored {
    #[sqlx(flatten)]
    connection: Connection,
    key_id: Option<String>,
    nonce: Option<Vec<u8>>,
    ciphertext: Option<Vec<u8>>,
}

/// Who lists a server's tools: an admin in the dashboard, or Hoot when it
/// refreshes the saved list of a shared connection.
#[derive(Clone)]
pub(super) enum By {
    Admin(Arc<auth::Session>),
    Hoot,
}

impl By {
    pub(super) async fn check(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        app: &App,
    ) -> Result<(), ApiError> {
        match self {
            Self::Admin(session) => auth::check_write(tx, session).await,
            Self::Hoot => {
                sqlx::query(
                    "SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 AND active",
                )
                .bind(&app.config.team_id)
                .bind(app.config.generation)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(ApiError::forbidden)?;
                Ok(())
            }
        }
    }

    pub(super) fn actor(&self) -> &str {
        match self {
            Self::Admin(session) => &session.actor,
            Self::Hoot => "",
        }
    }
}

struct PreviewPin {
    draft: Validated,
    headers: mcp_http::header::HeaderMap,
}

async fn for_discovery(app: &App, by: &By, id: Uuid, revision: i64) -> anyhow::Result<PreviewPin> {
    let mut tx = app.db.begin().await?;
    by.check(&mut tx, app).await?;
    let Stored {
        connection,
        key_id,
        nonce,
        ciphertext,
    } = sqlx::query_as(
        "SELECT c.id,c.revision,c.display_name,c.endpoint,c.auth,c.key_id,c.nonce,c.ciphertext
         FROM native_mcp_connections c JOIN workspace w USING(team_id,generation)
         WHERE c.team_id=$1 AND c.generation=$2 AND c.id=$3 AND c.revision=$4",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .bind(revision)
    .fetch_optional(&mut *tx)
    .await?
    .context("Native MCP connection changed")?;
    let draft = Draft {
        display_name: connection.display_name.clone(),
        endpoint: connection.endpoint.clone(),
        auth: serde_json::from_value(connection.auth.clone())?,
    }
    .validate()?;
    ensure!(
        draft.endpoint().as_str() == connection.endpoint,
        "Native MCP endpoint changed"
    );
    // Admin preview does not have a channel. Respect the workspace egress
    // allowlist, without adding an origin or changing channel policy.
    let allowed = sqlx::query_scalar::<_, bool>(
        "SELECT NOT EXISTS (SELECT 1 FROM workspace_network_rules WHERE team_id=$1 AND generation=$2)
             OR EXISTS (SELECT 1 FROM workspace_network_rules WHERE team_id=$1 AND generation=$2 AND origin=$3)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(draft.origin())
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        allowed,
        "Native MCP endpoint is outside the workspace allowlist"
    );
    tx.commit().await?;

    let secrets: Credentials = match (draft.auth(), key_id, nonce, ciphertext) {
        (AuthDraft::None, None, None, None) => BTreeMap::new(),
        (AuthDraft::Headers { .. }, Some(key_id), Some(nonce), Some(ciphertext)) => {
            let bundle = Bundle {
                revision,
                key_id,
                nonce,
                ciphertext,
            };
            let raw = Zeroizing::new(bundle.open(
                &app.config,
                "native_mcp",
                &connection.purpose(app.config.generation)?,
            )?);
            serde_json::from_str(&raw).context("Invalid saved MCP credentials")?
        }
        (AuthDraft::OauthApp { app_id }, None, None, None) => {
            let By::Admin(admin) = by else {
                anyhow::bail!("A personal sign-in is only used by its owner");
            };
            let headers = native_mcp_oauth::oauth_headers(
                app,
                admin,
                id,
                revision,
                draft.endpoint().as_str(),
                *app_id,
            )
            .await?;
            return Ok(PreviewPin { draft, headers });
        }
        _ => anyhow::bail!("Native MCP auth is not authorized"),
    };
    let headers = draft.headers(&secrets)?;
    Ok(PreviewPin { draft, headers })
}

struct DiscoveryGuard {
    app: App,
    by: By,
    id: Uuid,
    revision: i64,
    pin: PreviewPin,
    reviewed: super::native_mcp_tools::Binding,
    failure: Arc<Mutex<Option<ApiError>>>,
}

#[async_trait::async_trait]
impl Guard for DiscoveryGuard {
    async fn check(&self) -> anyhow::Result<()> {
        let live = for_discovery(&self.app, &self.by, self.id, self.revision)
            .await
            .inspect_err(|error| {
                // The transport intentionally drops error details. Preserve only
                // an already-sanitized database failure for a failed preview.
                if let Some(error) = preview_internal_error(error)
                    && let Ok(mut failure) = self.failure.lock()
                {
                    *failure = Some(error);
                }
            })?;
        let binding = current_catalog_binding(&self.app, &self.by, self.id, self.revision)
            .await
            .inspect_err(|error| {
                if error.status().is_server_error()
                    && let Ok(mut failure) = self.failure.lock()
                {
                    *failure = Some(error.clone());
                }
            })?;
        ensure!(
            binding == self.reviewed
                && live.draft.endpoint() == self.pin.draft.endpoint()
                && live.draft.display_name() == self.pin.draft.display_name()
                && live.draft.auth() == self.pin.draft.auth()
                && live.headers == self.pin.headers,
            "Native MCP connection changed"
        );
        Ok(())
    }

    async fn check_target(&self, url: &url::Url) -> anyhow::Result<()> {
        ensure!(
            url == self.pin.draft.endpoint(),
            "Unexpected native MCP endpoint"
        );
        Ok(())
    }
}

async fn discover(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Body<Disconnect>,
) -> Private {
    let admin = auth::require(&app, &headers, true).await?;
    let revision = parse(body)?.revision;
    let admin = Arc::new(admin);
    let by = By::Admin(admin.clone());
    let before = current_catalog_binding(&app, &by, id, revision).await?;
    let policy: i64 = sqlx::query_scalar(
        "SELECT network_revision FROM workspace WHERE team_id=$1 AND generation=$2",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&app.db)
    .await?;
    match fetch_preview(app.clone(), by, id, revision).await {
        Ok((preview, reviewed)) if reviewed == before => {
            let listed = serde_json::to_value(&preview).map_err(anyhow::Error::from)?;
            save_discovery(&app, &admin, id, revision, policy, &before, Some(preview)).await?;
            private(listed)
        }
        Ok(_) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "MCP connection changed during discovery.",
        )),
        Err(error) => {
            // Report only the sanitized existing error. A stale, disconnected
            // or unauthorized attempt must not change the new connection state.
            let _ = save_discovery(&app, &admin, id, revision, policy, &before, None).await;
            Err(error)
        }
    }
}

async fn save_discovery(
    app: &App,
    admin: &auth::Session,
    id: Uuid,
    revision: i64,
    policy: i64,
    reviewed: &super::native_mcp_tools::Binding,
    preview: Option<native_discovery::CatalogPreview>,
) -> Result<(), ApiError> {
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, admin).await?;
    let changed = sqlx::query(
        "INSERT INTO native_mcp_discovery_status
           (team_id,generation,connection_id,revision,endpoint,credential_instance,network_revision,tool_count,preview_actor)
         SELECT c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance,w.network_revision,$9,
                COALESCE(c.oauth_actor,'')
         FROM native_mcp_catalog_current_connections c JOIN workspace w USING(team_id,generation)
         WHERE (c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance,w.network_revision)
            =($1,$2,$3,$4,$5,$6,$7)
           AND (c.oauth_actor IS NULL OR c.oauth_actor=$8)
         ON CONFLICT (team_id,generation,connection_id,preview_actor) DO UPDATE SET
           revision=EXCLUDED.revision, endpoint=EXCLUDED.endpoint,
           credential_instance=EXCLUDED.credential_instance, network_revision=EXCLUDED.network_revision,
           tool_count=EXCLUDED.tool_count",
    )
    .bind(&app.config.team_id).bind(app.config.generation).bind(id).bind(revision)
    .bind(&reviewed.endpoint).bind(&reviewed.instance).bind(policy).bind(&admin.actor)
    .bind(preview.as_ref().map(|preview| preview.tools.len() as i32))
    .execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "MCP connection changed during discovery.",
        ));
    }
    if let Some(preview) = preview {
        super::native_mcp_tools::store(app, &mut tx, id, revision, reviewed, &admin.actor, preview)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn fetch_preview(
    app: App,
    by: By,
    id: Uuid,
    revision: i64,
) -> Result<
    (
        native_discovery::CatalogPreview,
        super::native_mcp_tools::Binding,
    ),
    ApiError,
> {
    let reviewed = current_catalog_binding(&app, &by, id, revision)
        .await
        .map_err(ApiError::native_mcp_preview)?;
    let guard_failure = Arc::new(Mutex::new(None));
    let preview = tokio::time::timeout(Duration::from_secs(12), async {
        let pin = for_discovery(&app, &by, id, revision).await?;
        ensure!(
            reviewed.endpoint == pin.draft.endpoint().as_str(),
            "Native MCP connection changed"
        );
        #[cfg(test)]
        if let Some(fixture) = app.setup.endpoint.as_deref() {
            let endpoint = pin.draft.endpoint().clone();
            let headers = pin.headers.clone();
            let guard = DiscoveryGuard {
                app: app.clone(),
                by: by.clone(),
                id,
                revision,
                pin,
                reviewed: reviewed.clone(),
                failure: guard_failure.clone(),
            };
            return native_discovery::list_fixture(&endpoint, fixture, headers, Arc::new(guard))
                .await;
        }
        let host = pin
            .draft
            .endpoint()
            .host_str()
            .context("MCP host missing")?;
        let observed = tokio::net::lookup_host((host, 443))
            .await?
            .map(|addr| addr.ip())
            .take(17)
            .collect::<Vec<_>>();
        let target = pin.draft.pin(&observed)?;
        let guard = DiscoveryGuard {
            app: app.clone(),
            by: by.clone(),
            id,
            revision,
            pin,
            reviewed: reviewed.clone(),
            failure: guard_failure.clone(),
        };
        native_discovery::list(
            id,
            revision,
            &target,
            guard.pin.headers.clone(),
            Arc::new(guard),
        )
        .await
    })
    .await;
    let mut preview = match preview {
        Ok(Ok(preview)) => preview,
        Ok(Err(error)) => {
            return Err(guard_failure
                .lock()
                .ok()
                .and_then(|mut failure| failure.take())
                .unwrap_or_else(|| preview_error(error)));
        }
        Err(_) => {
            return Err(guard_failure
                .lock()
                .ok()
                .and_then(|mut failure| failure.take())
                .unwrap_or_else(|| ApiError::bad("MCP discovery timed out.")));
        }
    };
    let current = current_catalog_binding(&app, &by, id, revision)
        .await
        .map_err(ApiError::native_mcp_preview)?;
    if current != reviewed {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "MCP connection changed during discovery.",
        ));
    }
    preview.fingerprint = reviewed.fingerprint(&app, id, revision, &preview.tools)?;
    Ok((preview, reviewed))
}

fn preview_internal_error(error: &anyhow::Error) -> Option<ApiError> {
    error
        .downcast_ref::<ApiError>()
        .filter(|error| error.status().is_server_error())
        .cloned()
        .or_else(|| {
            error
                .chain()
                .filter_map(|cause| cause.downcast_ref::<sqlx::Error>())
                .find(|error| !matches!(error, sqlx::Error::RowNotFound))
                .map(ApiError::database)
        })
        .map(ApiError::native_mcp_preview)
}

fn preview_error(error: anyhow::Error) -> ApiError {
    preview_internal_error(&error)
        .unwrap_or_else(|| ApiError::bad("MCP tools could not be listed for this connection."))
}

async fn current_catalog_binding(
    app: &App,
    by: &By,
    id: Uuid,
    revision: i64,
) -> Result<super::native_mcp_tools::Binding, ApiError> {
    let mut tx = app.db.begin().await?;
    by.check(&mut tx, app).await?;
    let binding = super::native_mcp_tools::binding(&mut tx, app, by.actor(), id, revision).await?;
    tx.commit().await?;
    Ok(binding)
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
    use tower::ServiceExt;

    async fn session(
        app: &App,
        request: Request<RouterBody>,
        actor: &str,
        csrf: bool,
    ) -> anyhow::Result<axum::response::Response> {
        let (cookie, token) = auth::fixture_session(app, actor).await?;
        let mut request = request;
        request
            .headers_mut()
            .insert(header::COOKIE, cookie.parse()?);
        request
            .headers_mut()
            .insert(header::ORIGIN, app.config.public_url.parse()?);
        if csrf {
            request.headers_mut().insert("x-csrf-token", token.parse()?);
        }
        Ok(web::router(app.clone()).oneshot(request).await?)
    }

    fn post(path: &str, data: Value) -> Request<RouterBody> {
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(RouterBody::from(data.to_string()))
            .unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_preview_keeps_permission_failure_internal(db: PgPool) -> anyhow::Result<()> {
        use axum::response::IntoResponse;

        let failure = sqlx::query(
            "DO $fixture$ BEGIN RAISE EXCEPTION 'synthetic private database text'
                     USING ERRCODE = '42501'; END; $fixture$",
        )
        .execute(&db)
        .await
        .unwrap_err();
        let (reason, code) = crate::telemetry::database(&failure);
        assert_eq!(
            (reason, code.as_deref()),
            ("database_permission", Some("42501"))
        );

        let failure = Err::<(), _>(failure)
            .context("synthetic private context")
            .unwrap_err();
        struct Writer(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Writer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || Writer(sink.clone()))
            .finish();
        let response = tracing::subscriber::with_default(subscriber, || {
            preview_error(failure).into_response()
        });
        let line = String::from_utf8(log.lock().unwrap().clone())?;
        assert!(line.contains("dashboard.api_error"));
        assert!(line.contains("native_mcp_preview"));
        assert!(line.contains("database_permission"));
        assert!(line.contains("42501"));
        assert!(!line.contains("synthetic private"));
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1024).await?)?;
        assert_eq!(
            body,
            json!({"error":"Hoot could not complete that request."})
        );

        let rejected = preview_error(anyhow::Error::new(ApiError::forbidden()));
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let missing = preview_error(anyhow::Error::new(sqlx::Error::RowNotFound));
        assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_discovery_oauth_status_follows_the_current_actor_and_grant(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let app = fixtures::app(db.clone()).await;
        assert_eq!(
            session(&app, post("/api/claim", json!({})), "U1", true)
                .await?
                .status(),
            StatusCode::NO_CONTENT
        );
        sqlx::query(
            "INSERT INTO dashboard_admin(team_id,actor,name) VALUES ($1,'U2','Other admin')",
        )
        .bind(&app.config.team_id)
        .execute(&db)
        .await?;
        sqlx::query("UPDATE workspace SET active=true WHERE team_id=$1")
            .bind(&app.config.team_id)
            .execute(&db)
            .await?;
        let endpoint = "https://mcp.exa.ai/mcp";
        let application = Uuid::new_v4();
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO native_mcp_oauth_apps(team_id,generation,id,revision,display_name,resource,specification) VALUES ($1,$2,$3,1,'Synthetic app',$4,'{}')")
            .bind(&app.config.team_id).bind(app.config.generation).bind(application).bind(endpoint).execute(&db).await?;
        sqlx::query("INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth) VALUES ($1,$2,$3,1,'Synthetic Exa',$4,$5)")
            .bind(&app.config.team_id).bind(app.config.generation).bind(id).bind(endpoint)
            .bind(json!({"kind":"oauth_app","app_id":application})).execute(&db).await?;
        sqlx::query("INSERT INTO native_mcp_oauth_grants(team_id,generation,connection_id,connection_revision,app_id,app_revision,actor,expires_at,key_id,nonce,ciphertext) VALUES ($1,$2,$3,1,$4,1,'U1',now()+interval '10 minutes','synthetic',decode(repeat('11',24),'hex'),decode(repeat('22',40),'hex'))")
            .bind(&app.config.team_id).bind(app.config.generation).bind(id).bind(application).execute(&db).await?;
        sqlx::query("INSERT INTO native_mcp_discovery_status(team_id,generation,connection_id,revision,endpoint,credential_instance,network_revision,tool_count,preview_actor)
          SELECT c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance,w.network_revision,2,c.oauth_actor
          FROM native_mcp_catalog_current_connections c JOIN workspace w USING(team_id,generation) WHERE c.id=$1")
            .bind(id).execute(&db).await?;
        let settings_app = &app;
        let listed = |actor: &'static str| async move {
            let result = session(
                settings_app,
                Request::get("/api/apps/mcp-connections").body(RouterBody::empty())?,
                actor,
                false,
            )
            .await?;
            assert_eq!(result.status(), StatusCode::OK);
            let value: Value = serde_json::from_slice(&to_bytes(result.into_body(), 8192).await?)?;
            Ok::<_, anyhow::Error>(value["connections"][0].clone())
        };
        let mine = listed("U1").await?;
        assert_eq!(mine["status"], "authorized");
        assert_eq!(mine["discovery"], "tools");
        assert_eq!(mine["icon"]["color"], "#1018EB");
        let other = listed("U2").await?;
        assert_eq!(other["status"], "needs_authorization");
        assert!(other["discovery"].is_null());
        sqlx::query("INSERT INTO native_mcp_oauth_grants(team_id,generation,connection_id,connection_revision,app_id,app_revision,actor,expires_at,key_id,nonce,ciphertext) VALUES ($1,$2,$3,1,$4,1,'U2',now()+interval '10 minutes','synthetic',decode(repeat('33',24),'hex'),decode(repeat('44',40),'hex'))")
            .bind(&app.config.team_id).bind(app.config.generation).bind(id).bind(application).execute(&db).await?;
        sqlx::query("INSERT INTO native_mcp_discovery_status(team_id,generation,connection_id,revision,endpoint,credential_instance,network_revision,tool_count,preview_actor)
          SELECT c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance,w.network_revision,0,c.oauth_actor
          FROM native_mcp_catalog_current_connections c JOIN workspace w USING(team_id,generation)
          WHERE c.id=$1 AND c.oauth_actor='U2'")
            .bind(id).execute(&db).await?;
        assert_eq!(listed("U2").await?["discovery"], "empty");
        assert_eq!(listed("U1").await?["discovery"], "tools");

        sqlx::query("UPDATE native_mcp_oauth_grants SET nonce=decode(repeat('55',24),'hex') WHERE connection_id=$1 AND actor='U1'")
            .bind(id).execute(&db).await?;
        let rotated = listed("U1").await?;
        assert_eq!(rotated["status"], "authorized");
        assert!(rotated["discovery"].is_null());
        assert_eq!(listed("U2").await?["discovery"], "empty");

        sqlx::query("DELETE FROM native_mcp_oauth_grants WHERE connection_id=$1 AND actor='U1'")
            .bind(id)
            .execute(&db)
            .await?;
        let expired = listed("U1").await?;
        assert_eq!(expired["status"], "needs_authorization");
        assert!(expired["discovery"].is_null());
        assert_eq!(listed("U2").await?["discovery"], "empty");
        Ok(())
    }

    #[test]
    fn credentials_reject_case_aliases_without_reporting_values() {
        let fields = BTreeMap::from([
            ("Authorization".into(), Zeroizing::new("fixture-one".into())),
            ("authorization".into(), Zeroizing::new("fixture-two".into())),
        ]);
        assert!(canonical_credentials(fields).is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_mcp_settings_save_redact_and_disconnect(db: PgPool) -> anyhow::Result<()> {
        let app = fixtures::app(db.clone()).await;
        // Claim through the production Apps/dashboard router with synthetic Slack.
        let claimed = session(&app, post("/api/claim", json!({})), "U1", true).await?;
        assert_eq!(claimed.status(), StatusCode::NO_CONTENT);
        let starter_path = "/api/apps/mcp-starters";
        let starter_request = || Request::get(starter_path).body(RouterBody::empty());
        let denied = session(&app, starter_request()?, "U2", false).await?;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let catalog = session(&app, starter_request()?, "U1", false).await?;
        assert_eq!(catalog.status(), StatusCode::OK);
        assert_eq!(catalog.headers()[header::CACHE_CONTROL], "no-store");
        let actual: Value =
            serde_json::from_slice(&to_bytes(catalog.into_body(), 64 * 1024).await?)?;
        assert_eq!(actual["starters"], serde_json::from_str::<Value>(STARTERS)?);

        let path = "/api/apps/mcp-connections";
        let input = json!({
            "display_name":"Fixture MCP", "endpoint":"https://mcp.example.org/mcp",
            "auth":{"kind":"headers","names":["authorization"]},
            "credentials":{"Authorization":"Bearer fixture-private-value"}
        });
        let no_csrf = session(&app, post(path, input.clone()), "U1", false).await?;
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
        let not_admin = session(&app, post(path, input.clone()), "U2", true).await?;
        assert_eq!(not_admin.status(), StatusCode::FORBIDDEN);
        let private_list = session(
            &app,
            Request::get(path).body(RouterBody::empty())?,
            "U2",
            false,
        )
        .await?;
        assert_eq!(private_list.status(), StatusCode::FORBIDDEN);
        let saved = session(&app, post(path, input), "U1", true).await?;
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(saved.headers()[header::CACHE_CONTROL], "no-store");
        let saved_body = to_bytes(saved.into_body(), 64 * 1024).await?;
        assert!(!std::str::from_utf8(&saved_body)?.contains("fixture-private-value"));
        let saved: Value = serde_json::from_slice(&saved_body)?;
        assert_eq!(saved["connection"]["status"], "saved");
        assert_eq!(
            saved["connection"]["auth"],
            json!({"kind":"headers","names":["authorization"]})
        );
        let id: Uuid = serde_json::from_value(saved["connection"]["id"].clone())?;
        let row: Connection = sqlx::query_as(
            "SELECT id,revision,display_name,endpoint,auth FROM native_mcp_connections WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&db)
        .await?;
        let bundle: Bundle = sqlx::query_as(
            "SELECT revision,key_id,nonce,ciphertext FROM native_mcp_connections WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&db)
        .await?;
        assert!(
            !bundle
                .ciphertext
                .windows("fixture-private-value".len())
                .any(|p| p == b"fixture-private-value")
        );
        let sealed = bundle.open(
            &app.config,
            "native_mcp",
            &row.purpose(app.config.generation)?,
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&sealed)?,
            json!({"authorization":"Bearer fixture-private-value"})
        );
        assert!(
            bundle
                .open(
                    &app.config,
                    "native_mcp",
                    &row.purpose(app.config.generation + 1)?
                )
                .is_err()
        );
        let mut wrong_endpoint = row;
        wrong_endpoint.endpoint = "https://mcp.example.org/other".into();
        assert!(
            bundle
                .open(
                    &app.config,
                    "native_mcp",
                    &wrong_endpoint.purpose(app.config.generation)?
                )
                .is_err()
        );

        let listing = session(
            &app,
            Request::get(path).body(RouterBody::empty())?,
            "U1",
            false,
        )
        .await?;
        assert_eq!(listing.status(), StatusCode::OK);
        let bytes = to_bytes(listing.into_body(), 64 * 1024).await?;
        assert!(!std::str::from_utf8(&bytes)?.contains("fixture-private-value"));
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes)?["connections"],
            json!([saved["connection"]])
        );
        // Block at the existing workspace allowlist before any DNS/network
        // request. This is an ordinary admin policy edit, not a mock transport.
        sqlx::query(
            "INSERT INTO workspace_network_rules(team_id,generation,origin) VALUES ($1,$2,'https://allowed.example.org')",
        )
        .bind(&app.config.team_id).bind(app.config.generation).execute(&db).await?;
        let blocked = session(
            &app,
            post(&format!("{path}/{id}/discover"), json!({"revision":1})),
            "U1",
            true,
        )
        .await?;
        assert_eq!(blocked.status(), StatusCode::BAD_REQUEST);
        let blocked = to_bytes(blocked.into_body(), 8192).await?;
        let text = std::str::from_utf8(&blocked)?;
        assert!(text.contains("MCP tools could not be listed"));
        assert!(!text.contains("fixture-private-value"));
        let disconnect = format!("{path}/{id}/disconnect");
        let stale = session(&app, post(&disconnect, json!({"revision":2})), "U1", true).await?;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        let gone = session(&app, post(&disconnect, json!({"revision":1})), "U1", true).await?;
        assert_eq!(gone.status(), StatusCode::OK);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM native_mcp_connections")
            .fetch_one(&db)
            .await?;
        assert_eq!(count, 0);

        let oauth = session(
            &app,
            post(
                path,
                json!({
                    "display_name":"OAuth Fixture MCP","endpoint":"https://mcp.example.org/mcp",
                    "auth":{"kind":"oauth_app","app_id":Uuid::new_v4()}
                }),
            ),
            "U1",
            true,
        )
        .await?;
        assert!(matches!(
            oauth.status(),
            StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
        ));
        Ok(())
    }
}
