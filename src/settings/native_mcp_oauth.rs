//! Workspace-admin OAuth registration and a one-use code exchange for native MCP.
use super::{Body, Bundle, parse};
use crate::{
    ApiError, App, audit, auth,
    broker::mcp::{
        native_draft::{AuthDraft, Draft, PinnedTarget},
        native_oauth::{
            self, Application, AuthorizationMetadata, Pending, ResourceMetadata, Scope, Verified,
            digest_state,
        },
    },
    oauth_flow::{NATIVE_MCP, Presented},
};
use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::time::Duration;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

mod dcr;

const LIMIT: i64 = 32;
const BUNDLE_PROVIDER: &str = "native_mcp_oauth";
type Private = Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError>;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/apps/mcp-oauth-apps", get(list).post(register))
        .route("/api/apps/mcp-oauth-apps/discover", post(discover))
        .route(
            "/api/apps/mcp-oauth-apps/register-public-client",
            post(dcr::register),
        )
        .route("/api/apps/mcp-connections/{id}/oauth", post(start))
        .route("/auth/mcp/{application}/callback", get(callback))
}

fn private(data: Value) -> Private {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(data)))
}

fn rejected() -> ApiError {
    ApiError::bad("The OAuth application or its reviewed metadata is unavailable.")
}

fn stale() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "The MCP authorization changed or expired.",
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    id: Uuid,
    display_name: String,
    resource: String,
    application: Application,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    revision: i64,
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: Option<Zeroizing<String>>,
    iss: Option<String>,
    error: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Binding {
    connection_revision: i64,
    resource: String,
    app_id: Uuid,
    app_revision: i64,
    specification: sqlx::types::Json<Application>,
}

impl Binding {
    fn scope(&self, app: &App, admin: &auth::Session, connection: Uuid) -> Scope {
        Scope {
            team: app.config.team_id.clone(),
            generation: app.config.generation,
            actor: admin.actor.clone(),
            dashboard_session: admin.id.clone(),
            connection,
            connection_revision: self.connection_revision,
            application: self.app_id,
            application_revision: self.app_revision,
        }
    }
}

async fn target(url: &Url) -> anyhow::Result<PinnedTarget> {
    let draft = Draft {
        display_name: "Native OAuth".into(),
        endpoint: url.to_string(),
        auth: AuthDraft::None,
    }
    .validate()?;
    let host = url.domain().context("invalid OAuth DNS name")?;
    let observed = tokio::net::lookup_host((host, 443))
        .await?
        .map(|addr| addr.ip())
        .take(17)
        .collect::<Vec<_>>();
    draft.pin(&observed)
}

#[derive(Debug)]
struct OAuthNetworkBlocked(String);

impl std::fmt::Display for OAuthNetworkBlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Allow {} in Network restrictions, then retry OAuth discovery.",
            self.0
        )
    }
}

impl std::error::Error for OAuthNetworkBlocked {}

async fn check_egress(
    tx: &mut Transaction<'_, Postgres>,
    app: &App,
    url: &Url,
) -> anyhow::Result<()> {
    let origin = url.origin().ascii_serialization();
    let allowed:bool=sqlx::query_scalar(
       "SELECT EXISTS (SELECT FROM workspace WHERE team_id=$1 AND generation=$2 AND active)
          AND (NOT EXISTS (SELECT FROM workspace_network_rules WHERE team_id=$1 AND generation=$2)
           OR EXISTS (SELECT FROM workspace_network_rules WHERE team_id=$1 AND generation=$2 AND origin=$3))",
    ).bind(&app.config.team_id).bind(app.config.generation).bind(&origin)
     .fetch_one(&mut **tx).await?;
    if allowed {
        Ok(())
    } else {
        Err(OAuthNetworkBlocked(origin).into())
    }
}

async fn metadata_guard(
    app: &App,
    admin: &auth::Session,
    resource: &Url,
    issuer: &Url,
) -> anyhow::Result<()> {
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, admin)
        .await
        .map_err(|_| anyhow::anyhow!("MCP OAuth is no longer authorized"))?;
    check_egress(&mut tx, app, resource).await?;
    check_egress(&mut tx, app, issuer).await?;
    tx.commit().await?;
    Ok(())
}

async fn metadata(
    app: &App,
    admin: &auth::Session,
    resource: &Url,
    candidates: Vec<Url>,
) -> anyhow::Result<(Url, Zeroizing<Vec<u8>>)> {
    for url in candidates {
        metadata_guard(app, admin, resource, &url).await?;
        let pinned = target(&url).await?;
        metadata_guard(app, admin, resource, &url).await?;
        let result = pinned.oauth_json(None).await;
        metadata_guard(app, admin, resource, &url).await?;
        if let Ok(body) = result {
            return Ok((url, body));
        }
    }
    anyhow::bail!("OAuth metadata is unavailable");
}

async fn verify(
    app: &App,
    admin: &auth::Session,
    spec: &Application,
    resource: &str,
) -> anyhow::Result<Verified> {
    tokio::time::timeout(Duration::from_secs(15), async {
        let reviewed = native_oauth::url(resource)?;
        let issuer = native_oauth::url(&spec.issuer)?;
        let (resource_result, issuer_result) = tokio::try_join!(
            metadata(
                app,
                admin,
                &reviewed,
                native_oauth::resource_metadata_targets(
                    &reviewed,
                    spec.resource_metadata_url.as_deref()
                )?
            ),
            metadata(
                app,
                admin,
                &reviewed,
                native_oauth::issuer_metadata_targets(&issuer)
            ),
        )?;
        spec.verify(
            resource,
            (&resource_result.0, &resource_result.1),
            (&issuer_result.0, &issuer_result.1),
        )
    })
    .await
    .context("OAuth metadata request timed out")?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Discover {
    resource: String,
}

fn blocked_response(error: &OAuthNetworkBlocked) -> Response {
    (
        StatusCode::BAD_REQUEST,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"error":error.to_string()})),
    )
        .into_response()
}

async fn discover(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Discover>,
) -> Result<Response, ApiError> {
    let admin = auth::require(&app, &headers, true).await?;
    let resource = native_oauth::url(&parse(body)?.resource).map_err(|_| rejected())?;
    let result = tokio::time::timeout(
        Duration::from_secs(18),
        discover_metadata(&app, &admin, &resource),
    )
    .await;
    match result {
        Ok(Ok(data)) => Ok(private(data)?.into_response()),
        Ok(Err(err)) if err.is::<OAuthNetworkBlocked>() => Ok(blocked_response(
            err.downcast_ref::<OAuthNetworkBlocked>()
                .expect("checked error type"),
        )),
        _ => Err(ApiError::bad(
            "No compatible public OAuth metadata was found. Check the server URL or enter the OAuth details manually.",
        )),
    }
}

async fn discover_metadata(
    app: &App,
    admin: &auth::Session,
    resource: &Url,
) -> anyhow::Result<Value> {
    metadata_guard(app, admin, resource, resource).await?;
    let pinned = target(resource).await?;
    metadata_guard(app, admin, resource, resource).await?;
    let challenge = pinned.oauth_challenge().await.unwrap_or(None);
    metadata_guard(app, admin, resource, resource).await?;
    let (metadata_url, resource_bytes) = metadata(
        app,
        admin,
        resource,
        native_oauth::resource_metadata_targets(resource, challenge.as_deref())?,
    )
    .await?;
    let resource_doc: ResourceMetadata = serde_json::from_slice(&resource_bytes)?;
    ensure!(
        resource_doc.resource == resource.as_str() && resource_doc.authorization_servers.len() == 1,
        "MCP server must advertise one exact OAuth issuer; otherwise use manual setup"
    );
    let issuer = native_oauth::url(&resource_doc.authorization_servers[0])?;
    let (issuer_url, issuer_bytes) = metadata(
        app,
        admin,
        resource,
        native_oauth::issuer_metadata_targets(&issuer),
    )
    .await?;
    let doc: AuthorizationMetadata = serde_json::from_slice(&issuer_bytes)?;
    let spec = Application {
        issuer: issuer.to_string(),
        authorization_endpoint: doc.authorization_endpoint.clone(),
        token_endpoint: doc.token_endpoint.clone(),
        client_id: "hoot-metadata-preview".into(),
        scopes: Vec::new(),
        resource_metadata_url: challenge,
    };
    spec.verify(
        resource.as_str(),
        (&metadata_url, &resource_bytes),
        (&issuer_url, &issuer_bytes),
    )?;
    for endpoint in [&spec.authorization_endpoint, &spec.token_endpoint] {
        metadata_guard(app, admin, resource, &native_oauth::url(endpoint)?).await?;
    }
    let scopes = resource_doc
        .scopes_supported
        .into_iter()
        .chain(doc.scopes_supported)
        .filter(|scope| scope != "offline_access" && native_oauth::valid_scope(scope))
        .take(48)
        .collect::<std::collections::BTreeSet<_>>();
    Ok(json!({
        "resource":resource.as_str(),"issuer":spec.issuer,
        "authorization_endpoint":spec.authorization_endpoint,"token_endpoint":spec.token_endpoint,
        "resource_metadata_url":spec.resource_metadata_url,
        "scopes_supported":scopes,
        "registration_endpoint":doc.registration_endpoint.as_deref()
            .and_then(|raw| native_oauth::url(raw).ok())
            .filter(|endpoint| endpoint.origin() == issuer.origin())
            .map(|endpoint| endpoint.to_string()),
    }))
}

async fn list(State(app): State<App>, headers: HeaderMap) -> Private {
    auth::require_read(&app, &headers).await?;
    let rows: Vec<(Uuid, i64, String, String)> = sqlx::query_as(
        "SELECT a.id,a.revision,a.display_name,a.resource
         FROM native_mcp_oauth_apps a JOIN workspace w USING(team_id,generation)
         WHERE a.team_id=$1 AND a.generation=$2 AND w.active
         ORDER BY a.display_name,a.id LIMIT $3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(LIMIT)
    .fetch_all(&app.db)
    .await?;
    let redirect_uri_template = format!(
        "{}/auth/mcp/{{id}}/callback",
        app.config.public_url.trim_end_matches('/')
    );
    let applications: Vec<_> = rows
        .into_iter()
        .map(|(id, revision, display_name, resource)| {
            json!({"id":id, "revision":revision, "display_name":display_name, "resource":resource,
               "redirect_uri":redirect_uri(&app,id)})
        })
        .collect();
    private(json!({"applications":applications,"redirect_uri_template":redirect_uri_template}))
}

fn redirect_uri(app: &App, id: Uuid) -> String {
    format!(
        "{}/auth/mcp/{id}/callback",
        app.config.public_url.trim_end_matches('/')
    )
}

async fn register(State(app): State<App>, headers: HeaderMap, body: Body<Register>) -> Private {
    let admin = auth::require(&app, &headers, true).await?;
    let input = parse(body)?;
    let selected = Draft {
        display_name: input.display_name,
        endpoint: input.resource,
        auth: AuthDraft::None,
    }
    .validate()
    .map_err(|_| rejected())?;
    let resource = selected.endpoint().as_str();
    verify(&app, &admin, &input.application, resource)
        .await
        .map_err(|_| rejected())?;
    save_application(
        &app,
        &admin,
        input.id,
        selected.display_name(),
        resource,
        input.application,
    )
    .await
}

async fn save_application(
    app: &App,
    admin: &auth::Session,
    id: Uuid,
    display_name: &str,
    resource: &str,
    specification: Application,
) -> Private {
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, admin).await?;
    if id.is_nil() {
        return Err(rejected());
    }
    let saved: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO native_mcp_oauth_apps(team_id,generation,id,revision,display_name,resource,specification)
         SELECT w.team_id,w.generation,$3,1,$4,$5,$6 FROM workspace w
         WHERE w.team_id=$1 AND w.generation=$2 AND w.active
           AND (SELECT count(*) FROM native_mcp_oauth_apps a
                WHERE a.team_id=w.team_id AND a.generation=w.generation)<$7
         ON CONFLICT(team_id,generation,id) DO NOTHING RETURNING id")
        .bind(&app.config.team_id).bind(app.config.generation).bind(id)
        .bind(display_name).bind(resource).bind(sqlx::types::Json(specification)).bind(LIMIT)
        .fetch_optional(&mut *tx).await?;
    saved.ok_or_else(stale)?;
    audit(
        &mut tx,
        &app.config.team_id,
        &admin.actor,
        "settings.mcp_oauth_app",
    )
    .await?;
    tx.commit().await?;
    private(json!({"id":id,"revision":1,"display_name":display_name,
        "resource":resource,"redirect_uri":redirect_uri(app,id)}))
}

// Must be called only inside the same transaction as the native connection
// write, after checking the current admin and locking this workspace.
pub(super) async fn check_binding(
    tx: &mut Transaction<'_, Postgres>,
    app: &App,
    id: Uuid,
    endpoint: &str,
) -> Result<(), ApiError> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT a.id FROM native_mcp_oauth_apps a JOIN workspace w USING(team_id,generation)
         WHERE a.team_id=$1 AND a.generation=$2 AND a.id=$3 AND a.resource=$4 AND w.active",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .bind(endpoint)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(rejected)?;
    Ok(())
}

async fn binding(
    tx: &mut Transaction<'_, Postgres>,
    app: &App,
    id: Uuid,
) -> Result<Binding, ApiError> {
    sqlx::query_as(
        "SELECT c.revision AS connection_revision,c.endpoint AS resource,
                a.id AS app_id,a.revision AS app_revision,a.specification
         FROM native_mcp_connections c JOIN workspace w USING(team_id,generation)
         JOIN native_mcp_oauth_apps a ON (a.team_id,a.generation,a.resource)=(c.team_id,c.generation,c.endpoint)
              AND a.id::text=c.auth->>'app_id'
         WHERE c.team_id=$1 AND c.generation=$2 AND c.id=$3 AND c.auth->>'kind'='oauth_app' AND w.active")
        .bind(&app.config.team_id).bind(app.config.generation).bind(id)
        .fetch_optional(&mut **tx).await?.ok_or_else(stale)
}

fn pending_purpose(scope: &Scope, state: &str) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&(
        "native-mcp-oauth-pending/v1",
        scope,
        state,
    ))?)
}

fn grant_purpose(scope: &Scope, endpoint: &str) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&(
        "native-mcp-oauth-grant/v1",
        scope.generation,
        scope.connection,
        scope.connection_revision,
        scope.application,
        scope.application_revision,
        &scope.actor,
        endpoint,
    ))?)
}

type ConsentPin = (Option<String>, Option<Vec<u8>>);

// Detect a newer consent attempt for this actor without touching the shared
// connection revision or taking the workspace lock across provider I/O.
async fn consent_pin(
    tx: &mut Transaction<'_, Postgres>,
    scope: &Scope,
) -> Result<ConsentPin, ApiError> {
    Ok(sqlx::query_as(
        "SELECT
            (SELECT state_digest FROM native_mcp_oauth_pending
             WHERE (team_id,generation,connection_id,actor)=($1,$2,$3,$4)),
            (SELECT nonce FROM native_mcp_oauth_grants
             WHERE (team_id,generation,connection_id,actor)=($1,$2,$3,$4))",
    )
    .bind(&scope.team)
    .bind(scope.generation)
    .bind(scope.connection)
    .bind(&scope.actor)
    .fetch_one(&mut **tx)
    .await?)
}

async fn start(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Body<Start>,
) -> Private {
    let admin = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    let first = binding(&mut tx, &app, id).await?;
    let scope = first.scope(&app, &admin, id);
    if scope.connection_revision != req.revision {
        return Err(stale());
    }
    let pin = consent_pin(&mut tx, &scope).await?;
    tx.commit().await?;
    let verified = verify(&app, &admin, &first.specification.0, &first.resource)
        .await
        .map_err(|_| rejected())?;
    let redirect = begin(&app, &admin, &scope, &pin, &verified).await?;
    // Starting consent does not advance the shared connection revision, so the
    // receipt repeats the revision this attempt is bound to.
    private(json!({"url":redirect.as_str(),"revision":scope.connection_revision}))
}

// Record one pending attempt for this actor and return the consent URL.
async fn begin(
    app: &App,
    admin: &auth::Session,
    scope: &Scope,
    pin: &ConsentPin,
    verified: &Verified,
) -> Result<Url, ApiError> {
    let id = scope.connection;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, admin).await?;
    if binding(&mut tx, app, id).await?.scope(app, admin, id) != *scope
        || consent_pin(&mut tx, scope).await? != *pin
    {
        return Err(stale());
    }
    let public = format!("{}/", app.config.public_url.trim_end_matches('/'));
    let (redirect, pending) = verified.start(scope.clone(), &public, Utc::now().timestamp())?;
    let payload = Zeroizing::new(serde_json::to_string(&pending).map_err(anyhow::Error::from)?);
    let sealed = Bundle::seal(
        &app.config,
        BUNDLE_PROVIDER,
        scope.connection_revision,
        &pending_purpose(scope, &pending.state_digest)?,
        &payload,
    )?;
    // A new attempt replaces this actor's older in-flight attempt, so only the
    // newest one can be claimed. The stored token is left in place: it stays
    // usable until the winning callback replaces it, and an abandoned or
    // failed attempt changes nothing.
    sqlx::query(
        "INSERT INTO native_mcp_oauth_pending(team_id,generation,connection_id,connection_revision,
           app_id,app_revision,actor,session_id,state_digest,key_id,nonce,ciphertext)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
         ON CONFLICT(team_id,generation,connection_id,actor) DO UPDATE SET
           connection_revision=excluded.connection_revision,app_id=excluded.app_id,
           app_revision=excluded.app_revision,session_id=excluded.session_id,
           state_digest=excluded.state_digest,key_id=excluded.key_id,nonce=excluded.nonce,
           ciphertext=excluded.ciphertext,claimed=false,expires_at=excluded.expires_at",
    )
    .bind(&scope.team)
    .bind(scope.generation)
    .bind(id)
    .bind(scope.connection_revision)
    .bind(scope.application)
    .bind(scope.application_revision)
    .bind(&scope.actor)
    .bind(&scope.dashboard_session)
    .bind(&pending.state_digest)
    .bind(sealed.key_id)
    .bind(sealed.nonce)
    .bind(sealed.ciphertext)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(redirect)
}

#[derive(sqlx::FromRow)]
struct Claimed {
    connection_id: Uuid,
    revision: i64,
    key_id: String,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

async fn callback(
    State(app): State<App>,
    Path(application): Path<Uuid>,
    headers: HeaderMap,
    req: Result<Query<Callback>, QueryRejection>,
) -> Redirect {
    if let Ok(Query(req)) = req
        && finish(&app, &headers, application, req).await.is_ok()
    {
        Redirect::to("/?connections&native_mcp_oauth=connected")
    } else {
        Redirect::to("/?connections&native_mcp_oauth=failed")
    }
}

async fn claim(
    tx: &mut Transaction<'_, Postgres>,
    app: &App,
    admin: &auth::Session,
    application: Uuid,
    state: &str,
) -> Result<Claimed, ApiError> {
    sqlx::query_as(
        "UPDATE native_mcp_oauth_pending p SET claimed=true
         FROM native_mcp_connections c,native_mcp_oauth_apps a
         WHERE p.team_id=$1 AND p.generation=$2 AND p.app_id=$3 AND p.state_digest=$4
           AND p.actor=$5 AND p.session_id=$6 AND NOT p.claimed AND p.expires_at>clock_timestamp()
           AND (c.team_id,c.generation,c.id,c.revision)=(p.team_id,p.generation,p.connection_id,p.connection_revision)
           AND (a.team_id,a.generation,a.id,a.revision,a.resource)=(p.team_id,p.generation,p.app_id,p.app_revision,c.endpoint)
           AND c.auth->>'kind'='oauth_app' AND c.auth->>'app_id'=a.id::text
         RETURNING p.connection_id,p.connection_revision AS revision,p.key_id,p.nonce,p.ciphertext")
        .bind(&app.config.team_id).bind(app.config.generation).bind(application).bind(state)
        .bind(&admin.actor).bind(&admin.id).fetch_optional(&mut **tx).await?.ok_or_else(stale)
}

#[derive(Deserialize)]
struct Token {
    token_type: String,
    access_token: Zeroizing<String>,
    expires_in: i64,
    scope: Option<String>,
}

impl Token {
    fn parse(bytes: &[u8], app: &Application) -> anyhow::Result<Self> {
        let t: Self = serde_json::from_slice(bytes)?;
        ensure!(
            NATIVE_MCP
                .token
                .admits(&Presented {
                    token_type: Some(&t.token_type),
                    access: &t.access_token,
                    refresh: None,
                    expires_in: Some(t.expires_in),
                    scope: t.scope.as_deref(),
                })
                .is_ok()
                && t.scope.as_deref().is_none_or(|scope| scope
                    .split_ascii_whitespace()
                    .all(|value| app.scopes.iter().any(|allowed| allowed == value))),
            "unsupported OAuth access token, scope or lifetime"
        );
        Ok(t)
    }
}

fn valid_bearer(token: &str) -> bool {
    NATIVE_MCP.token.text.accepts(token)
}

async fn finish(
    app: &App,
    headers: &HeaderMap,
    application: Uuid,
    req: Callback,
) -> Result<(), ApiError> {
    let admin = auth::require(app, headers, false).await?;
    let digest = digest_state(&req.state).map_err(|_| stale())?;
    let mut tx = app.db.begin().await?;
    // The callback has no JS CSRF header. The single-use, unpredictable state
    // is checked atomically with the authenticated initiating browser session.
    auth::check_write(&mut tx, &admin).await?;
    let row = claim(&mut tx, app, &admin, application, &digest).await?;
    let bound = binding(&mut tx, app, row.connection_id).await?;
    let scope = bound.scope(app, &admin, row.connection_id);
    tx.commit().await?;
    if req.error.is_some() {
        return Err(rejected());
    }
    let code = req.code.ok_or_else(rejected)?;
    let sealed = Bundle {
        revision: row.revision,
        key_id: row.key_id,
        nonce: row.nonce,
        ciphertext: row.ciphertext,
    };
    let plaintext = Zeroizing::new(sealed.open(
        &app.config,
        BUNDLE_PROVIDER,
        &pending_purpose(&scope, &digest)?,
    )?);
    let pending: Pending = serde_json::from_str(&plaintext).map_err(anyhow::Error::from)?;
    let verified = verify(app, &admin, &bound.specification.0, &bound.resource)
        .await
        .map_err(|_| rejected())?;
    let exchange = pending.redeem(
        &scope,
        &verified,
        &req.state,
        &code,
        req.iss.as_deref(),
        Utc::now().timestamp(),
    )?;
    let endpoint = tokio::time::timeout(Duration::from_secs(5), target(&exchange.endpoint))
        .await
        .map_err(|_| rejected())?
        .map_err(|_| rejected())?;
    // Metadata verification + DNS are outside the lock. Recheck the exact
    // privileged claim immediately before sending the one-use code.
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    if binding(&mut tx, app, row.connection_id)
        .await?
        .scope(app, &admin, row.connection_id)
        != scope
        || !has_claim(&mut tx, &scope, &digest).await?
    {
        return Err(stale());
    }
    check_egress(&mut tx, app, &exchange.endpoint)
        .await
        .map_err(|_| rejected())?;
    tx.commit().await?;
    let blob = endpoint
        .oauth_json(Some(&exchange.form))
        .await
        .map_err(|_| rejected())?;
    let token = Token::parse(&blob, &bound.specification.0).map_err(|_| rejected())?;
    let expires_at = Utc::now() + chrono::TimeDelta::seconds(token.expires_in.min(3600));
    let sealed = Bundle::seal(
        &app.config,
        BUNDLE_PROVIDER,
        scope.connection_revision,
        &grant_purpose(&scope, &bound.resource)?,
        &token.access_token,
    )?;
    publish(
        app,
        &admin,
        &scope,
        &digest,
        &exchange.endpoint,
        expires_at,
        sealed,
    )
    .await
}

// Store the new token and consume the winning attempt in one transaction.
// Until this commits, the actor's previous token is the one in use.
async fn publish(
    app: &App,
    admin: &auth::Session,
    scope: &Scope,
    digest: &str,
    token_endpoint: &Url,
    expires_at: chrono::DateTime<Utc>,
    sealed: Bundle,
) -> Result<(), ApiError> {
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, admin).await?;
    if binding(&mut tx, app, scope.connection)
        .await?
        .scope(app, admin, scope.connection)
        != *scope
        || !has_claim(&mut tx, scope, digest).await?
    {
        return Err(stale());
    }
    check_egress(&mut tx, app, token_endpoint)
        .await
        .map_err(|_| rejected())?;
    sqlx::query(
        "INSERT INTO native_mcp_oauth_grants(team_id,generation,connection_id,connection_revision,
            app_id,app_revision,actor,expires_at,key_id,nonce,ciphertext)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
         ON CONFLICT(team_id,generation,connection_id,actor) DO UPDATE SET
           connection_revision=excluded.connection_revision,app_id=excluded.app_id,app_revision=excluded.app_revision,
           expires_at=excluded.expires_at,key_id=excluded.key_id,nonce=excluded.nonce,
           ciphertext=excluded.ciphertext")
        .bind(&scope.team).bind(scope.generation).bind(scope.connection).bind(scope.connection_revision)
        .bind(scope.application).bind(scope.application_revision).bind(&scope.actor)
        .bind(expires_at).bind(sealed.key_id).bind(sealed.nonce).bind(sealed.ciphertext)
        .execute(&mut *tx).await?;
    sqlx::query("DELETE FROM native_mcp_oauth_pending WHERE team_id=$1 AND generation=$2 AND state_digest=$3")
        .bind(&scope.team).bind(scope.generation).bind(digest).execute(&mut *tx).await?;
    audit(
        &mut tx,
        &scope.team,
        &admin.actor,
        "settings.mcp_oauth_authorized",
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn has_claim(
    tx: &mut Transaction<'_, Postgres>,
    scope: &Scope,
    digest: &str,
) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM native_mcp_oauth_pending
         WHERE (team_id,generation,connection_id,connection_revision,app_id,app_revision,actor,session_id,state_digest)
         =($1,$2,$3,$4,$5,$6,$7,$8,$9) AND claimed AND expires_at>clock_timestamp())")
        .bind(&scope.team).bind(scope.generation).bind(scope.connection).bind(scope.connection_revision)
        .bind(scope.application).bind(scope.application_revision).bind(&scope.actor).bind(&scope.dashboard_session)
        .bind(digest).fetch_one(&mut **tx).await?)
}

pub(super) async fn oauth_authorized(
    app: &App,
    actor: &auth::Session,
    id: Uuid,
    revision: i64,
    endpoint: &str,
    application: Uuid,
) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(
           SELECT FROM native_mcp_oauth_grants g
           JOIN native_mcp_connections c ON (c.team_id,c.generation,c.id,c.revision)
                =(g.team_id,g.generation,g.connection_id,g.connection_revision)
           JOIN native_mcp_oauth_apps a ON (a.team_id,a.generation,a.id,a.revision,a.resource)
                =(g.team_id,g.generation,g.app_id,g.app_revision,c.endpoint)
           JOIN workspace w ON (w.team_id,w.generation)=(g.team_id,g.generation)
           WHERE (g.team_id,g.generation,g.connection_id,g.connection_revision,g.app_id,g.actor,c.endpoint)
                =($1,$2,$3,$4,$5,$6,$7)
            AND c.auth->>'kind'='oauth_app' AND c.auth->>'app_id'=a.id::text
            AND w.active AND g.expires_at>clock_timestamp())",
    ).bind(&app.config.team_id).bind(app.config.generation).bind(id).bind(revision)
     .bind(application).bind(&actor.actor).bind(endpoint).fetch_one(&app.db).await?)
}

/// OAuth access stays with the authorizing administrator until channel/user
/// authorization is separately implemented; this is only for admin discovery.
pub(super) async fn oauth_headers(
    app: &App,
    actor: &auth::Session,
    id: Uuid,
    revision: i64,
    endpoint: &str,
    application: Uuid,
) -> anyhow::Result<mcp_http::header::HeaderMap> {
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, actor).await?;
    let bound = binding(&mut tx, app, id).await?;
    let scope = bound.scope(app, actor, id);
    ensure!(
        scope.connection_revision == revision
            && bound.resource == endpoint
            && scope.application == application,
        "MCP OAuth connection changed"
    );
    let sealed:Bundle = sqlx::query_as(
        "SELECT connection_revision AS revision,key_id,nonce,ciphertext FROM native_mcp_oauth_grants
         WHERE (team_id,generation,connection_id,connection_revision,app_id,app_revision,actor)=($1,$2,$3,$4,$5,$6,$7)
           AND expires_at>clock_timestamp()")
        .bind(&scope.team).bind(scope.generation).bind(scope.connection).bind(scope.connection_revision)
        .bind(scope.application).bind(scope.application_revision).bind(&scope.actor).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let token = Zeroizing::new(sealed.open(
        &app.config,
        BUNDLE_PROVIDER,
        &grant_purpose(&scope, endpoint)?,
    )?);
    ensure!(valid_bearer(&token), "Invalid saved MCP OAuth token");
    let raw = Zeroizing::new(format!("Bearer {}", *token));
    let mut value = HeaderValue::from_str(&raw)?;
    value.set_sensitive(true);
    let mut headers = mcp_http::header::HeaderMap::new();
    headers.insert(mcp_http::header::AUTHORIZATION, value);
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixtures, web};
    use axum::{
        body::{Body as TestBody, to_bytes},
        http::Request,
    };
    use sqlx::PgPool;
    use tower::ServiceExt;

    #[test]
    fn native_oauth_rejects_scope_expansion_and_invalid_token_shapes() {
        let metadata = Application {
            issuer: "https://issuer.example.org/".into(),
            authorization_endpoint: "https://issuer.example.org/authorize".into(),
            token_endpoint: "https://issuer.example.org/token".into(),
            client_id: "fixture".into(),
            scopes: vec!["read".into()],
            resource_metadata_url: None,
        };
        let result = json!({"token_type":"Bearer","access_token":"fixture-token._~+","expires_in":600,"scope":"read"});
        assert!(Token::parse(&serde_json::to_vec(&result).unwrap(), &metadata).is_ok());
        for (key, bad) in [
            ("scope", json!("read write")),
            ("expires_in", json!(0)),
            ("token_type", json!("mac")),
            ("access_token", json!("token\nwith-break")),
        ] {
            let mut changed = result.clone();
            changed[key] = bad;
            assert!(Token::parse(&serde_json::to_vec(&changed).unwrap(), &metadata).is_err());
        }
    }

    #[test]
    fn native_oauth_token_rule_edges() {
        let metadata = Application {
            issuer: "https://issuer.example.org/".into(),
            authorization_endpoint: "https://issuer.example.org/authorize".into(),
            token_endpoint: "https://issuer.example.org/token".into(),
            client_id: "fixture".into(),
            scopes: vec!["read".into(), "tools".into()],
            resource_metadata_url: None,
        };
        let result = json!({"token_type":"bearer","access_token":"fixture","expires_in":1});
        let parsed = |change: &dyn Fn(&mut Value)| {
            let mut changed = result.clone();
            change(&mut changed);
            Token::parse(&serde_json::to_vec(&changed).unwrap(), &metadata)
        };
        let accepted =
            |key: &'static str, value: Value| parsed(&|data| data[key] = value.clone()).is_ok();
        // The scope may be left out and may be narrower, in any order. A
        // refresh token is never read.
        assert!(parsed(&|_| {}).is_ok());
        assert!(accepted("token_type", json!("BEARER")));
        assert!(accepted("scope", json!(null)));
        assert!(accepted("scope", json!("tools  read")));
        assert!(accepted("scope", json!("")));
        assert!(accepted("refresh_token", json!("not stored")));
        assert!(accepted("access_token", json!("a".repeat(8000))));
        assert!(accepted("access_token", json!("abc==")));
        assert!(accepted("access_token", json!("a-._~+/9")));
        let token = parsed(&|data| data["expires_in"] = json!(86_400)).unwrap();
        assert_eq!(token.expires_in, 86_400);
        for (key, bad) in [
            ("scope", json!("read ".repeat(410))),
            ("scope", json!(["read"])),
            ("scope", json!("read,tools")),
            ("access_token", json!("a".repeat(8001))),
            ("access_token", json!("")),
            ("access_token", json!("=abc")),
            ("access_token", json!("ab=c")),
            ("access_token", json!("two words")),
            ("access_token", json!("semi;colon")),
            ("access_token", json!(7)),
            ("expires_in", json!(-1)),
            ("expires_in", json!("600")),
            ("expires_in", json!(600.5)),
            ("expires_in", json!(null)),
            ("token_type", json!(null)),
            ("token_type", json!("")),
        ] {
            assert!(!accepted(key, bad.clone()), "{key}: {bad}");
        }
        for missing in ["token_type", "access_token", "expires_in"] {
            assert!(
                parsed(&|data| drop(data.as_object_mut().unwrap().remove(missing))).is_err(),
                "{missing}"
            );
        }
        assert!(Token::parse(b"[]", &metadata).is_err());
        assert!(Token::parse(b"not json", &metadata).is_err());
    }

    fn post(path: &str, data: &Value) -> Request<TestBody> {
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(TestBody::from(data.to_string()))
            .unwrap()
    }

    async fn session(
        app: &App,
        mut req: Request<TestBody>,
        actor: &str,
        csrf: bool,
    ) -> anyhow::Result<axum::response::Response> {
        let (cookie, token) = auth::fixture_session(app, actor).await?;
        req.headers_mut().insert(header::COOKIE, cookie.parse()?);
        req.headers_mut()
            .insert(header::ORIGIN, app.config.public_url.parse()?);
        if csrf {
            req.headers_mut().insert("x-csrf-token", token.parse()?);
        }
        Ok(web::router(app.clone()).oneshot(req).await?)
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_oauth_apps_route_denies_unchosen_egress_and_stale_callback(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let app = fixtures::app(db.clone()).await;
        assert_eq!(
            session(&app, post("/api/claim", &json!({})), "U1", true)
                .await?
                .status(),
            StatusCode::NO_CONTENT
        );
        sqlx::query("INSERT INTO workspace_network_rules(team_id,generation,origin) VALUES($1,$2,'https://approved.example.org')")
            .bind(&app.config.team_id).bind(app.config.generation).execute(&db).await?;
        let id = Uuid::new_v4();
        let input = json!({"id":id,"display_name":"Synthetic registration",
            "resource":"https://unchosen.example.org/mcp",
            "application":{"issuer":"https://issuer.example.org/","authorization_endpoint":"https://issuer.example.org/authorize",
                "token_endpoint":"https://issuer.example.org/token","client_id":"synthetic","scopes":["read"]}});
        let path = "/api/apps/mcp-oauth-apps";
        assert_eq!(
            session(&app, post(path, &input), "U2", true)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            session(&app, post(path, &input), "U1", false)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        let blocked = session(&app, post(path, &input), "U1", true).await?;
        assert_eq!(blocked.status(), StatusCode::BAD_REQUEST);
        let discover_path = "/api/apps/mcp-oauth-apps/discover";
        let discovered = json!({"resource":"https://unchosen.example.org/mcp"});
        assert_eq!(
            session(&app, post(discover_path, &discovered), "U2", true)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        let discovery = session(&app, post(discover_path, &discovered), "U1", true).await?;
        assert_eq!(discovery.status(), StatusCode::BAD_REQUEST);
        let message: Value = serde_json::from_slice(&to_bytes(discovery.into_body(), 2048).await?)?;
        assert!(
            message["error"]
                .as_str()
                .unwrap()
                .contains("Allow https://unchosen.example.org in Network restrictions")
        );
        let empty: i64 = sqlx::query_scalar("SELECT count(*) FROM native_mcp_oauth_apps")
            .fetch_one(&db)
            .await?;
        assert_eq!(empty, 0);
        let list = session(
            &app,
            Request::get(path).body(TestBody::empty())?,
            "U1",
            false,
        )
        .await?;
        assert_eq!(list.status(), StatusCode::OK);
        assert_eq!(list.headers()[header::CACHE_CONTROL], "no-store");
        let list: Value = serde_json::from_slice(&to_bytes(list.into_body(), 8192).await?)?;
        assert_eq!(list["applications"], json!([]));
        assert!(
            list["redirect_uri_template"]
                .as_str()
                .unwrap()
                .ends_with("/auth/mcp/{id}/callback")
        );
        let callback = Request::get(format!(
            "/auth/mcp/{id}/callback?state={}&code=synthetic-code",
            "a".repeat(43)
        ))
        .body(TestBody::empty())?;
        let callback = session(&app, callback, "U1", false).await?;
        assert_eq!(callback.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            callback.headers()[header::LOCATION],
            "/?connections&native_mcp_oauth=failed"
        );
        let tokens: i64 = sqlx::query_scalar("SELECT count(*) FROM native_mcp_oauth_grants")
            .fetch_one(&db)
            .await?;
        assert_eq!(tokens, 0);
        Ok(())
    }

    const RESOURCE: &str = "https://mcp.example.org/tools";

    fn reviewed() -> Application {
        Application {
            issuer: "https://issuer.example.org/".into(),
            authorization_endpoint: "https://issuer.example.org/authorize".into(),
            token_endpoint: "https://issuer.example.org/token".into(),
            client_id: "synthetic".into(),
            scopes: vec!["read".into()],
            resource_metadata_url: None,
        }
    }

    // The same check the routes run, on local documents instead of a fetch.
    fn verified() -> anyhow::Result<Verified> {
        let spec = reviewed();
        let (resource, issuer) = spec.metadata_targets(RESOURCE)?;
        spec.verify(
            RESOURCE,
            (
                &resource,
                &serde_json::to_vec(
                    &json!({"resource":RESOURCE,"authorization_servers":[spec.issuer]}),
                )?,
            ),
            (
                &issuer,
                &serde_json::to_vec(&json!({"issuer":spec.issuer,
                    "authorization_endpoint":spec.authorization_endpoint,
                    "token_endpoint":spec.token_endpoint,"response_types_supported":["code"],
                    "token_endpoint_auth_methods_supported":["none"],
                    "code_challenge_methods_supported":["S256"]}))?,
            ),
        )
    }

    fn done<T>(result: Result<T, ApiError>) -> anyhow::Result<T> {
        result.map_err(|error| anyhow::anyhow!("{error:?}"))
    }

    // The database half of the Authorize route. Returns the consent state.
    async fn authorize(app: &App, admin: &auth::Session, id: Uuid) -> anyhow::Result<String> {
        let mut tx = app.db.begin().await?;
        let scope = done(binding(&mut tx, app, id).await)?.scope(app, admin, id);
        let pin = done(consent_pin(&mut tx, &scope).await)?;
        tx.commit().await?;
        let consent = done(begin(app, admin, &scope, &pin, &verified()?).await)?;
        assert_eq!(
            consent.origin().ascii_serialization(),
            "https://issuer.example.org"
        );
        let state = consent.query_pairs().find(|(name, _)| name == "state");
        Ok(state.context("consent URL has no state")?.1.into_owned())
    }

    async fn claim_state(
        app: &App,
        admin: &auth::Session,
        application: Uuid,
        state: &str,
    ) -> Result<(), ApiError> {
        let mut tx = app.db.begin().await?;
        claim(&mut tx, app, admin, application, &digest_state(state)?).await?;
        tx.commit().await?;
        Ok(())
    }

    // The database half of a successful callback, after the provider answered.
    async fn store(
        app: &App,
        admin: &auth::Session,
        id: Uuid,
        state: &str,
        token: &str,
    ) -> Result<(), ApiError> {
        let mut tx = app.db.begin().await?;
        let scope = binding(&mut tx, app, id).await?.scope(app, admin, id);
        tx.commit().await?;
        let sealed = Bundle::seal(
            &app.config,
            BUNDLE_PROVIDER,
            scope.connection_revision,
            &grant_purpose(&scope, RESOURCE)?,
            token,
        )?;
        publish(
            app,
            admin,
            &scope,
            &digest_state(state)?,
            &native_oauth::url(&reviewed().token_endpoint)?,
            Utc::now() + chrono::TimeDelta::minutes(10),
            sealed,
        )
        .await
    }

    async fn bearer(
        app: &App,
        admin: &auth::Session,
        id: Uuid,
        application: Uuid,
    ) -> anyhow::Result<String> {
        let headers = oauth_headers(app, admin, id, 1, RESOURCE, application).await?;
        Ok(headers[mcp_http::header::AUTHORIZATION]
            .to_str()?
            .to_owned())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_oauth_restart_keeps_the_grant_until_a_callback_replaces_it(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let app = fixtures::app(db.clone()).await;
        let headers = auth::admin_headers(&app).await;
        let admin = done(auth::require(&app, &headers, true).await)?;
        sqlx::query("UPDATE workspace SET active=true WHERE team_id=$1")
            .bind(&app.config.team_id)
            .execute(&db)
            .await?;
        let application = Uuid::new_v4();
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO native_mcp_oauth_apps(team_id,generation,id,revision,display_name,resource,specification) VALUES ($1,$2,$3,1,'Synthetic app',$4,$5)")
            .bind(&app.config.team_id).bind(app.config.generation).bind(application).bind(RESOURCE)
            .bind(sqlx::types::Json(reviewed())).execute(&db).await?;
        sqlx::query("INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth) VALUES ($1,$2,$3,1,'Synthetic tools',$4,$5)")
            .bind(&app.config.team_id).bind(app.config.generation).bind(id).bind(RESOURCE)
            .bind(json!({"kind":"oauth_app","app_id":application})).execute(&db).await?;
        let authorized = || oauth_authorized(&app, &admin, id, 1, RESOURCE, application);
        let grant = || async {
            sqlx::query_as::<_, (i64, Vec<u8>)>(
                "SELECT count(*) OVER (),nonce FROM native_mcp_oauth_grants WHERE connection_id=$1",
            )
            .bind(id)
            .fetch_one(&db)
            .await
        };

        // First authorization.
        let first = authorize(&app, &admin, id).await?;
        assert!(!done(authorized().await)?);
        done(claim_state(&app, &admin, application, &first).await)?;
        done(store(&app, &admin, id, &first, "first-token").await)?;
        assert_eq!(
            bearer(&app, &admin, id, application).await?,
            "Bearer first-token"
        );
        let (_, original) = grant().await?;

        // Starting again keeps the stored grant and the shared revision.
        let second = authorize(&app, &admin, id).await?;
        assert!(done(authorized().await)?);
        assert_eq!(
            bearer(&app, &admin, id, application).await?,
            "Bearer first-token"
        );
        assert_eq!(grant().await?, (1, original.clone()));
        let revision: i64 =
            sqlx::query_scalar("SELECT revision FROM native_mcp_connections WHERE id=$1")
                .bind(id)
                .fetch_one(&db)
                .await?;
        assert_eq!(revision, 1);

        // A newer attempt supersedes the abandoned one; neither touched the grant.
        let third = authorize(&app, &admin, id).await?;
        let superseded = claim_state(&app, &admin, application, &second).await;
        assert_eq!(superseded.unwrap_err().status(), StatusCode::CONFLICT);
        assert_eq!(grant().await?, (1, original.clone()));

        // A callback the provider declined uses up its attempt and stores nothing.
        let mut declined = Request::get(format!(
            "/auth/mcp/{application}/callback?state={third}&error=access_denied"
        ))
        .body(TestBody::empty())?;
        *declined.headers_mut() = headers.clone();
        let declined = web::router(app.clone()).oneshot(declined).await?;
        assert_eq!(
            declined.headers()[header::LOCATION],
            "/?connections&native_mcp_oauth=failed"
        );
        let used: bool = sqlx::query_scalar(
            "SELECT claimed FROM native_mcp_oauth_pending WHERE connection_id=$1",
        )
        .bind(id)
        .fetch_one(&db)
        .await?;
        assert!(used);
        assert_eq!(
            bearer(&app, &admin, id, application).await?,
            "Bearer first-token"
        );

        // An exchange still in flight when a newer attempt starts cannot store its token.
        let fourth = authorize(&app, &admin, id).await?;
        let late = store(&app, &admin, id, &third, "late-token").await;
        assert_eq!(late.unwrap_err().status(), StatusCode::CONFLICT);
        assert_eq!(grant().await?, (1, original.clone()));

        // An expired attempt cannot be claimed and leaves the grant alone.
        sqlx::query("UPDATE native_mcp_oauth_pending SET expires_at=clock_timestamp()-interval '1 second' WHERE connection_id=$1")
            .bind(id).execute(&db).await?;
        let expired = claim_state(&app, &admin, application, &fourth).await;
        assert_eq!(expired.unwrap_err().status(), StatusCode::CONFLICT);
        assert_eq!(
            bearer(&app, &admin, id, application).await?,
            "Bearer first-token"
        );

        // The winning callback replaces the grant and consumes its attempt.
        let fifth = authorize(&app, &admin, id).await?;
        done(claim_state(&app, &admin, application, &fifth).await)?;
        done(store(&app, &admin, id, &fifth, "second-token").await)?;
        assert_eq!(
            bearer(&app, &admin, id, application).await?,
            "Bearer second-token"
        );
        let (rows, replaced) = grant().await?;
        assert_eq!(rows, 1);
        assert_ne!(replaced, original);
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM native_mcp_oauth_pending")
            .fetch_one(&db)
            .await?;
        assert_eq!(pending, 0);
        Ok(())
    }
}
