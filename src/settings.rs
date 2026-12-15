//! Dashboard settings. Never send a credential back to a client. Both test and
//! save contact the provider, outside the database write transaction.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::providers::{apps::Target, connection};
use anyhow::{Context, anyhow, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{ApiError, App, Config, Source, Workspace, audit, auth, policy, workspace};

mod apps;
pub(crate) mod credentials;
pub(crate) mod grants;
mod installed;
mod oauth;
pub mod setup;
mod vault;
pub fn routes() -> Router<App> {
    let mut routes = Router::new();
    let id = connection::id();
    if connection::scope().is_ok() && credentials::oauth(id).is_ok() {
        routes = routes
            .route(&format!("/api/{id}/authorize"), post(oauth::start))
            .route(&format!("/auth/{id}/callback"), get(oauth::callback));
    }
    routes
        .route("/api/github/authorize", post(oauth::github_start))
        .route("/auth/github/callback", get(oauth::github_callback))
        .route("/api/plugins/{plugin}/authorize", post(grants::start))
        .route("/auth/plugins/{plugin}/callback", get(grants::callback))
        .route("/api/settings", get(settings))
        .route("/api/apps", get(apps::list))
        .route("/api/channel", post(preview))
        .route("/api/channels", get(channels))
        .route("/api/models", post(models))
        .route("/api/settings/credentials", post(credentials::save))
        .route("/api/settings/test", post(test))
        .route("/api/settings/save", post(save))
        .route("/api/settings/disconnect", post(disconnect))
        .route("/api/settings/activate", post(activate))
        .route("/api/settings/pause", post(pause))
        .route("/api/settings/pause-channel", post(pause_channel))
        .layer(DefaultBodyLimit::max(16 * 1024))
}

type Response = Result<Json<Value>, ApiError>;
type Body<T> = Result<Json<T>, JsonRejection>;

// Don't surface serde rejection details. Malformed input may contain a secret.
fn parse<T>(body: Body<T>) -> Result<T, ApiError> {
    body.map(|Json(v)| v)
        .map_err(|_| ApiError::bad("Invalid settings request."))
}

fn stale() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "Settings changed or the test expired. Refresh and test again.",
    )
}

async fn response(app: &App, w: &Workspace) -> Response {
    let channels:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',channel,'name',name,'active',active,'reply_mode',reply_mode,'pending_sources',pending_sources)
        FROM channel_settings WHERE team_id=$1 AND generation=$2 ORDER BY name,channel")
        .bind(&w.team_id).bind(w.generation).fetch_all(&app.db).await?;
    let forms = credentials::forms(app).await?;
    let configured = |id: &str| {
        forms
            .iter()
            .any(|form| form["id"] == id && form["source"] != "none")
    };
    Ok(Json(json!({
        "credential_forms":forms,
        "channels":channels,
        "revision": w.revision,
        "active": w.active,
        "pending_sources":w.pending_sources,
        "channel": (!w.channel.is_empty()).then_some(&w.channel),
        "openrouter": (!w.model.is_empty()).then(|| json!({
            "model": w.model,
            "tools": w.tools,
        })),
        "github_app_available":configured("github_app"),
        "github_oauth_available": configured("github_oauth"),
        "github":(!w.github_owner.is_empty()).then_some(&w.github_owner),
        "linear_oauth_available":configured(connection::id()),"linear_oauth":w.linear_oauth,
        "linear_writes": w.linear_writes, "reply_mode":w.reply_mode,
        "linear": (connection::scope().is_ok() && !w.linear_scope.is_empty()).then_some("All accessible projects"),
        "datadog": (!w.datadog_site.is_empty()).then_some(&w.datadog_site),
        "sentry": (!w.project_id.is_empty()).then(|| json!({
            "org": w.org,
            "project": w.project,
            "environment": w.environment,
        })),
    })))
}

async fn settings(State(app): State<App>, headers: HeaderMap) -> Response {
    auth::require(&app, &headers, false).await?;
    response(&app, &workspace(&app).await?).await
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
enum Provider {
    OpenRouter,
    Sentry,
    Shared,
    Datadog,
    Github,
}

impl TryFrom<String> for Provider {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        [
            Self::OpenRouter,
            Self::Sentry,
            Self::Shared,
            Self::Datadog,
            Self::Github,
        ]
        .into_iter()
        .find(|p| p.name() == value && !value.is_empty())
        .ok_or("unknown provider")
    }
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Sentry => "sentry",
            Self::Shared => connection::id(),
            Self::Github => "github",
            Self::Datadog => "datadog",
        }
    }
}

#[derive(sqlx::FromRow)]
struct Bundle {
    key_id: String,
    revision: i64,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

impl Bundle {
    // One connection per provider. JSON tuple boundaries prevent ambiguities
    // even when IDs contain punctuation or look like another field.
    fn context(
        team: &str,
        provider: &str,
        revision: i64,
        key_id: &str,
        purpose: &str,
    ) -> anyhow::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "hoot/credential/v1",
            team,
            provider,
            "shared",
            purpose,
            revision,
            key_id,
        ))?)
    }

    fn seal(
        config: &Config,
        provider: &str,
        revision: i64,
        purpose: &str,
        key: &str,
    ) -> anyhow::Result<Self> {
        let aad = Self::context(&config.team_id, provider, revision, &config.key_id, purpose)?;
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ciphertext = XChaCha20Poly1305::new((&config.key).into())
            .encrypt(
                &nonce,
                Payload {
                    msg: key.as_bytes(),
                    aad: &aad,
                },
            )
            .map_err(|_| anyhow!("credential encryption failed"))?;
        Ok(Self {
            key_id: config.key_id.clone(),
            revision,
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }

    fn open(&self, config: &Config, provider: &str, purpose: &str) -> anyhow::Result<String> {
        ensure!(self.key_id == config.key_id, "wrong credential key version");
        ensure!(self.nonce.len() == 24, "invalid credential nonce");
        let aad = Self::context(
            &config.team_id,
            provider,
            self.revision,
            &config.key_id,
            purpose,
        )?;
        let bytes = XChaCha20Poly1305::new((&config.key).into())
            .decrypt(
                XNonce::from_slice(&self.nonce),
                Payload {
                    msg: &self.ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| anyhow!("credential authentication failed"))?;
        String::from_utf8(bytes).map_err(|_| anyhow!("invalid credential encoding"))
    }
}

/// Fetch on demand, so rotation also takes effect in other processes.
pub async fn secret(app: &App, provider: &str) -> anyhow::Result<String> {
    load_secret(app, provider, None, false).await
}

/// Do not hand a worker a newly rotated credential for a request authorized
/// before the rotation. Model-only switches retain the original data scope.
pub async fn run_secret(
    app: &App,
    provider: &str,
    scope_revision: i64,
) -> anyhow::Result<Zeroizing<String>> {
    load_secret(app, provider, Some(scope_revision), false)
        .await
        .map(Zeroizing::new)
}

// The grant pins the installation. Resolve its signing key on each use.
async fn github_key(app: &App, binding: &str) -> anyhow::Result<String> {
    let cfg = credentials::github_app(app)
        .await?
        .context("GitHub App disabled")?;
    let prefix = format!("server:{}:{}:", cfg.id, cfg.owner);
    let installation = binding
        .strip_prefix(&prefix)
        .context("GitHub App changed")?
        .parse::<u64>()?;
    ensure!(installation > 0, "Invalid installation");
    Ok(format!(
        "app:{}:{installation}:{}",
        cfg.id,
        cfg.pem.as_str()
    ))
}

pub(crate) async fn load_secret(
    app: &App,
    provider: &str,
    scope: Option<i64>,
    write: bool,
) -> anyhow::Result<String> {
    if scope.is_none() && provider == connection::id() {
        connection::scope()?;
    }
    let bundle = credential_bundle(app, provider, scope, write).await?;
    let key = bundle.open(&app.config, provider, "active")?;
    if provider == "github" && key.starts_with("server:") {
        return github_key(app, &key).await;
    }
    if (provider == connection::id() || provider == "github") && key.starts_with("oauth:") {
        return oauth::authorization(app, provider, bundle.revision, &Zeroizing::new(key), write)
            .await;
    }
    Ok(key)
}

async fn stored_bundle(app: &App, provider: &str, scope: Option<i64>) -> anyhow::Result<Bundle> {
    credential_bundle(app, provider, scope, false).await
}

async fn credential_bundle(
    app: &App,
    provider: &str,
    scope: Option<i64>,
    write: bool,
) -> anyhow::Result<Bundle> {
    let resource = if scope.is_some() && provider == connection::id() {
        Some(connection::scope()?)
    } else {
        None
    };
    sqlx::query_as::<_, Bundle>(
        "SELECT c.revision, c.nonce, c.ciphertext, c.key_id
           FROM connection_credentials c JOIN workspace w USING (team_id)
          WHERE w.team_id = $1 AND w.generation = $2 AND c.provider = $3
            AND NOT EXISTS(SELECT FROM plugin_installations i WHERE i.team_id=w.team_id AND i.plugin_id=c.provider AND i.state<>'enabled')
            AND ($4::bigint IS NULL OR (w.active AND EXISTS (
                SELECT 1 FROM channel_settings s WHERE s.team_id=w.team_id AND s.generation=w.generation
                AND s.active AND s.scope_revision=$4
                -- An approved grant of this plugin, or none at all for the model key.
                AND (EXISTS (SELECT 1 FROM channel_grants g
                      WHERE (g.team_id,g.generation,g.channel,g.scope_revision)
                          = (s.team_id,s.generation,s.channel,s.scope_revision)
                        AND g.plugin_id=c.provider AND g.approved
                        AND (c.provider<>$5 OR (g.connection_id='shared' AND w.linear_scope=$6
                          AND g.operation=$7
                          AND g.connection_revision=c.revision AND g.resource=jsonb_build_object('scope',w.linear_scope))))
                  OR c.provider<>$5 AND NOT EXISTS (SELECT 1 FROM channel_grants g
                      WHERE (g.team_id,g.generation,g.channel,g.scope_revision)
                          = (s.team_id,s.generation,s.channel,s.scope_revision)
                        AND g.plugin_id=c.provider)))))
            AND c.revision = CASE c.provider WHEN 'openrouter' THEN w.openrouter_key_revision
                                            WHEN 'sentry' THEN w.sentry_key_revision
                    WHEN 'github' THEN w.github_key_revision WHEN $5 THEN w.linear_key_revision WHEN 'datadog' THEN w.datadog_key_revision END",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(provider)
    .bind(scope)
    .bind(connection::id())
    .bind(resource)
    .bind(if write {"write"}else{"read"})
    .fetch_optional(&app.db)
    .await?
    .context("credential is missing or out of date")
}

// Startup checks local integrity only. An expired or revoked OAuth grant
// must not keep administrators from opening the dashboard to reconnect.
pub async fn check(app: &App) -> anyhow::Result<()> {
    let w = workspace(app).await?;
    for (provider, configured) in [
        ("openrouter", !w.model.is_empty()),
        ("sentry", !w.project_id.is_empty()),
        (connection::id(), !w.linear_scope.is_empty()),
        ("github", !w.github_owner.is_empty()),
        ("datadog", !w.datadog_site.is_empty()),
    ] {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM connection_credentials WHERE team_id=$1 AND provider=$2)",
        )
        .bind(&w.team_id)
        .bind(provider)
        .fetch_one(&app.db)
        .await?;
        ensure!(exists == configured, "inconsistent credential state");
        if configured && !crate::registry::disabled(app, provider).await? {
            let bundle = stored_bundle(app, provider, None).await?;
            let raw = Zeroizing::new(bundle.open(&app.config, provider, "active")?);
            if provider == "github" && raw.starts_with("server:") {
                drop(Zeroizing::new(github_key(app, &raw).await?));
            } else if provider == "github" && raw.starts_with("app:") {
                crate::providers::github::installation::validate(&raw)?;
            } else if provider == "github" || provider == connection::id() && w.linear_oauth {
                oauth::decode(&raw)?;
            }
        }
    }
    Ok(())
}

async fn key_for(
    app: &App,
    provider: Provider,
    key: Option<String>,
) -> Result<Zeroizing<String>, ApiError> {
    let key = match key.filter(|s| !s.is_empty()) {
        Some(k) => k,
        None => secret(app, provider.name())
            .await
            .map_err(|_| ApiError::bad("Enter a service credential and test again."))?,
    };
    let key = Zeroizing::new(key);
    if key.len() > 8192 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ApiError::bad("Invalid credential format."));
    }
    Ok(key)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelRequest {
    key: Option<String>,
}

async fn models(State(app): State<App>, headers: HeaderMap, body: Body<ModelRequest>) -> Response {
    auth::require(&app, &headers, true).await?;
    let key = key_for(&app, Provider::OpenRouter, parse(body)?.key).await?;
    // No shared catalog cache: each fetch uses the exact candidate key.
    let models = app.providers.models(&key).await.map_err(|_| {
        ApiError::bad("Cannot load OpenRouter models. Check your API key and retry.")
    })?;
    Ok(Json(json!({ "models": models })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestRequest {
    revision: i64,
    provider: Provider,
    key: Option<String>,
    model: Option<String>,
    org: Option<String>,
    project: Option<String>,
    environment: Option<String>,
    target: Option<String>,
}

enum Selection {
    Model { id: String, tools: bool },
    Source(Source),
    App(Target),
}

impl Selection {
    fn provider(&self) -> Provider {
        match self {
            Self::Model { .. } => Provider::OpenRouter,
            Self::Source(_) => Provider::Sentry,
            Self::App(Target::Shared(_)) => Provider::Shared,
            Self::App(Target::Github(_)) => Provider::Github,
            Self::App(Target::Datadog(_)) => Provider::Datadog,
        }
    }

    async fn retest(&self, app: &App, key: &str) -> Result<(), ApiError> {
        let matches = match self {
            Self::App(target) => {
                if !target.valid() {
                    return Err(ApiError::bad("Check the connection scope or Datadog site."));
                }
                if matches!(target, Target::Github(_)) {
                    return app
                        .providers
                        .read_external(key, target, None)
                        .await
                        .map(|_| ())
                        .map_err(|_| {
                            ApiError::bad(
                                "Check GitHub App installation, repository access and owner.",
                            )
                        });
                }
                if let Target::Datadog(site) = target {
                    return app.providers.verify_datadog(key, site).await.map_err(|_| {
                        ApiError::bad("Check the Datadog site, API key and application key.")
                    });
                }
                app.providers
                    .read_external(key, target, None)
                    .await
                    .map_err(|_| {
                        ApiError::bad(
                            "Check workspace access. Both keys must belong to the same workspace.",
                        )
                    })?;
                true
            }
            Self::Model { id, tools } => verify_model(app, key, id).await? == *tools,
            Self::Source(source) => verify_source(app, key, source).await? == source.project_id,
        };
        if !matches {
            return Err(stale());
        }
        Ok(())
    }
}

async fn verify_model(app: &App, key: &str, model_id: &str) -> Result<bool, ApiError> {
    let model = app
        .providers
        .models(key)
        .await
        .map_err(|_| ApiError::bad("Cannot load the OpenRouter catalog."))?
        .into_iter()
        .find(|m| m.chat && m.id == model_id)
        .ok_or_else(|| {
            ApiError::bad("This model is unavailable for chat. Refresh and choose another.")
        })?;
    app.providers.test_model(key, &model).await.map_err(|_| {
        ApiError::bad(
            "OpenRouter chat or tool test failed. Check the key, route and account limits.",
        )
    })?;
    Ok(model.tools)
}

async fn verify_source(app: &App, key: &str, source: &Source) -> Result<String, ApiError> {
    if source.project_id == Source::ALL {
        let orgs = app
            .providers
            .sentry_choices(key, None, None)
            .await
            .map_err(|_| ApiError::bad("Cannot discover Sentry organizations. Check org:read."))?;
        for org in orgs.iter().take(20) {
            let projects = app
                .providers
                .sentry_choices(key, Some(org), None)
                .await
                .map_err(|_| {
                    ApiError::bad("Cannot list Sentry projects. Check organization access.")
                })?;
            if !projects.is_empty() {
                return Ok(Source::ALL.into());
            }
        }
        return Err(ApiError::bad(
            "No accessible Sentry projects in the first 20 organizations.",
        ));
    }
    app.providers.verify_sentry(key, source).await
        .ok().filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::bad("Cannot verify Sentry issue access. Check the token, organization, project and environment."))
}

const TEST_TTL: Duration = Duration::from_secs(300);

struct Candidate {
    session_id: String,
    generation: i64,
    selection: Selection,
    key: Bundle,
    expires: Instant,
    supplied: bool,
}

/// An opaque token points to exactly one tested candidate. No secret round-trip
/// through the browser. Restarting the service invalidates outstanding tests.
#[derive(Default)]
pub struct Candidates(Mutex<HashMap<Uuid, Candidate>>);

impl Candidates {
    async fn insert(&self, id: Uuid, candidate: Candidate) -> Result<(), ApiError> {
        let mut map = self.0.lock().await;
        map.retain(|_, c| {
            c.expires > Instant::now()
                && (c.session_id != candidate.session_id
                    || c.selection.provider() != candidate.selection.provider())
        });
        if map.len() >= 128 {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many pending connection tests.",
            ));
        }
        map.insert(id, candidate);
        Ok(())
    }

    async fn take(&self, id: Uuid, session_id: &str) -> Result<Candidate, ApiError> {
        let mut map = self.0.lock().await;
        if !map
            .get(&id)
            .is_some_and(|c| c.session_id == session_id && c.expires > Instant::now())
        {
            return Err(stale());
        }
        map.remove(&id).ok_or_else(stale)
    }
}

fn field(value: Option<String>) -> Result<String, ApiError> {
    value
        .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or_else(|| ApiError::bad("Missing or invalid connection settings."))
}

async fn test(State(app): State<App>, headers: HeaderMap, body: Body<TestRequest>) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let provider = req.provider.name();
    if crate::registry::disabled(&app, provider).await? {
        return Err(stale());
    }
    let start = std::time::Instant::now();
    let span = tracing::info_span!("connection", provider);
    let result = tracing::Instrument::instrument(test_connection(&app, session, req), span).await;
    crate::diag::connection("connection.test", provider, start, &result);
    result
}

async fn test_connection(app: &App, session: auth::Session, req: TestRequest) -> Response {
    let app = app.clone();
    let w = workspace(&app).await?;
    if w.revision != req.revision {
        return Err(stale());
    }
    let supplied = req.key.as_ref().is_some_and(|s| !s.is_empty());
    if req.provider == Provider::Shared
        && ((!supplied && w.linear_oauth)
            || req.key.as_deref().is_some_and(|k| k.starts_with("oauth:")))
    {
        return Err(ApiError::bad(
            "Reconnect with OAuth or supply a replacement API key.",
        ));
    }
    if req.provider == Provider::Github {
        return Err(ApiError::bad("Log in with GitHub in Apps."));
    }
    let key = key_for(&app, req.provider, req.key).await?;
    let selection = match req.provider {
        Provider::Github => unreachable!(),
        Provider::Shared | Provider::Datadog => {
            let selection = Selection::App(if req.provider == Provider::Shared {
                if req.target.is_some() {
                    return Err(ApiError::bad(
                        "Refresh Hoot to review workspace access before connecting.",
                    ));
                }
                Target::Shared(connection::scope()?)
            } else {
                Target::Datadog(field(req.target)?)
            });
            selection.retest(&app, &key).await?;
            selection
        }
        Provider::OpenRouter => {
            let id = field(req.model)?;
            let tools = verify_model(&app, &key, &id).await?;
            Selection::Model { id, tools }
        }
        Provider::Sentry if req.target.as_deref() == Some("all") => {
            if req.org.is_some() || req.project.is_some() || req.environment.is_some() {
                return Err(ApiError::bad(
                    "Choose either all projects or one Sentry target.",
                ));
            }
            let source = Source::all_projects();
            verify_source(&app, &key, &source).await?;
            Selection::Source(source)
        }
        Provider::Sentry => {
            if req.target.is_some() {
                return Err(ApiError::bad("Unknown Sentry scope."));
            }
            // Resolve one level at a time. Only a complete, verified source
            // creates a test proof. Never silently choose among multiple matches.
            let mut scope = HashMap::<&str, String>::new();
            for (name, supplied, failure, empty) in [
                (
                    "org",
                    req.org,
                    "Cannot list Sentry organizations. Check the token and org:read.",
                    "No supported Sentry organizations are visible to this token.",
                ),
                (
                    "project",
                    req.project,
                    "Cannot list Sentry projects. Check organization access and org:read.",
                    "No supported Sentry projects are visible in this organization.",
                ),
                (
                    "environment",
                    req.environment,
                    "Cannot list Sentry environments. Check project access and project:read.",
                    "No supported Sentry environments found. Check that the project has received events.",
                ),
            ] {
                let value = if supplied.is_some() {
                    field(supplied)?
                } else {
                    let mut options = app
                        .providers
                        .sentry_choices(
                            &key,
                            scope.get("org").map(String::as_str),
                            scope.get("project").map(String::as_str),
                        )
                        .await
                        .map_err(|_| ApiError::bad(failure))?;
                    match options.len() {
                        0 => return Err(ApiError::bad(empty)),
                        1 => options.remove(0),
                        _ => {
                            return Ok(Json(
                                json!({"choose":name,"options":options,"scope":scope}),
                            ));
                        }
                    }
                };
                scope.insert(name, value);
            }
            let mut source = Source {
                org: field(scope.remove("org"))?,
                project: field(scope.remove("project"))?,
                environment: field(scope.remove("environment"))?,
                project_id: String::new(),
            };
            source.project_id = verify_source(&app, &key, &source).await?;
            Selection::Source(source)
        }
    };
    let id = Uuid::new_v4();
    let mut reply = json!({"test_id":id, "expires_in":TEST_TTL.as_secs()});
    if let Selection::Model { tools, .. } = &selection {
        reply["tools"] = json!(tools);
    }
    if let Selection::Source(source) = &selection {
        reply["source"] =
            json!({"org":source.org,"project":source.project,"environment":source.environment});
    }
    let candidate = Candidate {
        session_id: session.id,
        generation: w.generation,
        selection,
        key: Bundle::seal(
            &app.config,
            req.provider.name(),
            w.revision,
            &id.to_string(),
            &key,
        )?,
        expires: Instant::now() + TEST_TTL,
        supplied,
    };
    app.candidates.insert(id, candidate).await?;
    Ok(Json(reply))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    test_id: Uuid,
}

async fn save(State(app): State<App>, headers: HeaderMap, body: Body<SaveRequest>) -> Response {
    let id = parse(body)?.test_id;
    let session = auth::require(&app, &headers, true).await?;
    let candidate = app.candidates.take(id, &session.id).await?;
    persist(&app, &headers, id, candidate).await
}

async fn persist(app: &App, headers: &HeaderMap, id: Uuid, candidate: Candidate) -> Response {
    persist_checked(app, Some(headers), None, id, candidate).await
}

async fn persist_checked(
    app: &App,
    headers: Option<&HeaderMap>,
    setup: Option<(&auth::Session, Option<Uuid>)>,
    id: Uuid,
    candidate: Candidate,
) -> Response {
    let w = workspace(app).await?;
    if candidate.generation != w.generation || candidate.key.revision != w.revision {
        return Err(stale());
    }
    let provider = candidate.selection.provider().name();
    if crate::registry::disabled(app, provider).await? {
        return Err(stale());
    }
    let key = Zeroizing::new(candidate.key.open(&app.config, provider, &id.to_string())?);
    let oauth = (provider == connection::id() || provider == "github") && key.starts_with("oauth:");
    let token = if oauth {
        Some(oauth::decode(&key)?)
    } else {
        None
    };
    let server = provider == "github" && key.starts_with("server:");
    let header = if server {
        Some(Zeroizing::new(github_key(app, &key).await?))
    } else {
        token.as_ref().map(|t| Zeroizing::new(t.header()))
    };
    let credential = header.as_ref().unwrap_or(&key);
    candidate.selection.retest(app, credential).await?;
    let sealed = Bundle::seal(&app.config, provider, w.revision + 1, "active", &key)?;
    let writes = if provider != connection::id() {
        false
    } else if let Some(token) = token {
        token.writes
    } else {
        connection::credentials(&key)?.1.is_some()
    };
    drop(key);
    let current;
    let (session, consume) = if let Some(input) = setup {
        input
    } else {
        current = auth::require(app, headers.ok_or_else(stale)?, !oauth && !server).await?;
        (&current, None)
    };

    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, session).await?;
    if session.id != candidate.session_id || Instant::now() >= candidate.expires {
        return Err(stale());
    }
    if let Some(id) = consume {
        let used=sqlx::query("DELETE FROM plugin_setup_candidates WHERE id=$1 AND team_id=$2 AND session_id=$3 AND plugin_id=$4 AND connection_id='shared' AND expires_at>now()")
            .bind(id).bind(&w.team_id).bind(&session.id).bind(provider).execute(&mut *tx).await?;
        if used.rows_affected() != 1 {
            return Err(stale());
        }
    }
    // The legacy grant trigger approves every non-pending source, including
    // on paused channels. Stage new or expanded scopes before committing.
    let stage = match &candidate.selection {
        Selection::Source(s) => {
            s.project_id != w.project_id
                || s.environment != w.environment
                || s.org != w.org
                || s.project != w.project
        }
        Selection::App(Target::Github(owner)) => owner != &w.github_owner,
        Selection::App(Target::Datadog(site)) => site != &w.datadog_site,
        Selection::App(Target::Shared(scope)) => {
            scope != &w.linear_scope || (writes && !w.linear_writes)
        }
        Selection::Model { .. } => false,
    };
    // A scope expansion on an already shared connection still requires the
    // existing activation review. A same-scope rotation needs no new approval.
    let pause = stage && w.active && sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS(SELECT 1 FROM channel_grants g JOIN channel_settings c USING(team_id,generation,channel)
        WHERE g.team_id=$1 AND g.generation=$2 AND g.plugin_id=$3 AND g.connection_id='shared' AND g.approved AND c.active)"
    ).bind(&w.team_id).bind(w.generation).bind(provider).fetch_one(&mut *tx).await?;
    let mut pending = w.pending_sources.clone();
    if stage && !pending.iter().any(|p| p == provider) {
        pending.push(provider.to_owned());
    }
    let saved = match &candidate.selection {
        Selection::App(target)=>{
            sqlx::query_as::<_,Workspace>("UPDATE workspace SET
            github_owner=CASE WHEN $4='github' THEN $5 ELSE github_owner END,
            github_key_revision=CASE WHEN $4='github' THEN revision+1 ELSE github_key_revision END,
            linear_oauth=CASE WHEN $4=$10 THEN $7 ELSE linear_oauth END,
            linear_writes=CASE WHEN $4=$10 THEN $6 ELSE linear_writes END,
            linear_scope=CASE WHEN $4=$10 THEN $5 ELSE linear_scope END,
            datadog_site=CASE WHEN $4='datadog' THEN $5 ELSE datadog_site END,
            linear_key_revision=CASE WHEN $4=$10 THEN revision+1 ELSE linear_key_revision END,
            datadog_key_revision=CASE WHEN $4='datadog' THEN revision+1 ELSE datadog_key_revision END,
            revision=revision+1,active=$8, pending_sources=$9,scope_revision=scope_revision+(NOT $8)::int
            WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *")
            .bind(&w.team_id).bind(w.generation).bind(w.revision).bind(provider).bind(target.id()).bind(writes).bind(oauth).bind(w.active && !pause).bind(&pending).bind(connection::id()).fetch_optional(&mut *tx).await?
        }
        Selection::Model { id, tools } => {
            sqlx::query_as::<_, Workspace>(
                "UPDATE workspace
                SET model=$4, tools=$5, model_revision=model_revision+1,
                    openrouter_key_revision=revision+1, revision=revision+1,
                    active=active AND NOT $6, scope_revision=scope_revision+$6::boolean::int
              WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
            )
            .bind(&w.team_id)
            .bind(w.generation)
            .bind(w.revision)
            .bind(id)
            .bind(tools)
            .bind(candidate.supplied)
            .fetch_optional(&mut *tx)
            .await?
        }
        Selection::Source(source) => {
            sqlx::query_as::<_, Workspace>(
                "UPDATE workspace
                SET org=$4, project=$5, project_id=$6, environment=$7,
                    sentry_key_revision=revision+1, revision=revision+1,
                    active=$8, pending_sources=$9, scope_revision=scope_revision+(NOT $8)::int
              WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
            )
            .bind(&w.team_id)
            .bind(w.generation)
            .bind(w.revision)
            .bind(&source.org)
            .bind(&source.project)
            .bind(&source.project_id)
            .bind(&source.environment).bind(w.active && !pause).bind(&pending)
            .fetch_optional(&mut *tx)
            .await?
        }
    }
    .ok_or_else(stale)?;
    if stage {
        sqlx::query(
            "UPDATE channel_settings SET pending_sources=array_append(pending_sources,$3)
          WHERE team_id=$1 AND generation=$2 AND NOT ($3=ANY(pending_sources))",
        )
        .bind(&w.team_id)
        .bind(w.generation)
        .bind(provider)
        .execute(&mut *tx)
        .await?;
    }
    if pause || (!saved.active && provider == "openrouter") {
        pause_all(&mut tx, &saved).await?;
    }
    sqlx::query(
        "INSERT INTO connection_credentials (team_id, provider, revision, key_id, nonce, ciphertext)
         VALUES ($1,$2,$3,$4,$5,$6)
         ON CONFLICT (team_id, provider) DO UPDATE SET
            revision=excluded.revision, key_id=excluded.key_id,
            nonce=excluded.nonce, ciphertext=excluded.ciphertext",
    ).bind(&w.team_id).bind(provider).bind(sealed.revision).bind(sealed.key_id)
        .bind(sealed.nonce).bind(sealed.ciphertext).execute(&mut *tx).await?;
    audit(
        &mut tx,
        &w.team_id,
        &session.actor,
        &format!("settings.save.{provider}"),
    )
    .await?;
    tx.commit().await?;
    response(app, &saved).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelRequest {
    channel: String,
}

async fn channels(State(app): State<App>, headers: HeaderMap) -> Response {
    auth::require(&app, &headers, false).await?;
    let channels = app.slack.channels().await.map_err(|_| {
        ApiError::bad("Could not list Slack channels. Enter an internal public channel ID.")
    })?;
    Ok(Json(json!({ "channels": channels })))
}

async fn channel(app: &App, id: &str) -> Result<crate::Channel, ApiError> {
    app.slack
        .channel(id, None)
        .await
        .ok()
        .filter(|c| c.id == id)
        .ok_or_else(|| {
            ApiError::bad("Choose an internal public Slack channel and invite Hoot first.")
        })
}

async fn preview(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<ChannelRequest>,
) -> Response {
    auth::require(&app, &headers, true).await?;
    let id = parse(body)?.channel;
    Ok(Json(json!(channel(&app, &id).await?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activation {
    plugin: Option<installed::Selection>,
    sources: Option<Vec<Provider>>,
    revision: i64,
    add_source: Option<Provider>,
    channel: String,
}

/// The sources an activation would approve. Settings still keep approvals in
/// the legacy columns until the settings API writes grants directly. The
/// `channel_grants` triggers derive the runtime grants from the result.
fn without_pending(mut w: Workspace) -> Workspace {
    for provider in &w.pending_sources {
        match provider.as_str() {
            "sentry" => {
                w.org.clear();
                w.project.clear();
                w.project_id.clear();
                w.environment.clear();
            }
            "github" => w.github_owner.clear(),
            id if id == connection::id() => {
                w.linear_scope.clear();
                w.linear_writes = false;
                w.linear_oauth = false;
            }
            "datadog" => w.datadog_site.clear(),
            _ => {}
        }
    }
    w
}

async fn activate(State(app): State<App>, headers: HeaderMap, body: Body<Activation>) -> Response {
    let admin = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let mut w = workspace(&app).await?;
    let add = req.add_source.map(|p| p.name());
    let channel_state: Option<(bool, String, Vec<String>, i64)> = sqlx::query_as(
        "SELECT active,reply_mode,pending_sources,scope_revision FROM channel_settings
        WHERE team_id=$1 AND generation=$2 AND channel=$3",
    )
    .bind(&w.team_id)
    .bind(w.generation)
    .bind(&req.channel)
    .fetch_optional(&app.db)
    .await?;
    let active = channel_state.as_ref().is_some_and(|c| c.0);
    if req.revision != w.revision
        || (req.plugin.is_none() && active != add.is_some())
        || (req.plugin.is_some() && (add.is_some() || req.sources.is_some()))
    {
        return Err(stale());
    }
    let (_, mode, pending, old_scope) =
        channel_state.unwrap_or((false, "mentions".into(), vec![], 0));
    w.channel = req.channel.clone();
    w.pending_sources = pending;
    if let Some(name) = add {
        if !w.pending_sources.iter().any(|p| p == name) {
            return Err(stale());
        }
        w.pending_sources.retain(|p| p != name);
        w = without_pending(w);
    } else if !active {
        w.pending_sources.clear();
        if let Some(selected) = req.sources.or_else(|| req.plugin.as_ref().map(|_| vec![])) {
            for (provider, connected) in [
                (Provider::Sentry, !w.project_id.is_empty()),
                (Provider::Shared, !w.linear_scope.is_empty()),
                (Provider::Datadog, !w.datadog_site.is_empty()),
                (Provider::Github, !w.github_owner.is_empty()),
            ] {
                if connected && !selected.contains(&provider) {
                    w.pending_sources.push(provider.name().into());
                }
            }
            w = without_pending(w);
        }
    }
    if w.model.is_empty()
        || (req.plugin.is_none()
            && w.project_id.is_empty()
            && w.linear_scope.is_empty()
            && w.datadog_site.is_empty()
            && w.github_owner.is_empty())
    {
        return Err(ApiError::bad(
            "Set up OpenRouter and at least one data source first.",
        ));
    }

    // No workspace locks during provider I/O. A concurrent pause bumps revision
    // even if already paused, preventing an older activation from taking effect.
    app.slack
        .verify()
        .await
        .map_err(|_| ApiError::bad("Cannot verify the Slack installation."))?;
    app.slack
        .verify_socket()
        .await
        .map_err(|_| ApiError::bad("Check the Slack app token and enable Socket Mode."))?;
    channel(&app, &req.channel).await?;
    let request = policy::Request::activation(&w, &admin.actor, &req.channel);
    if !policy::allow(&app, &w, &request, &app.db).await? {
        return Err(ApiError::forbidden());
    }
    if let Some(plugin) = &req.plugin {
        plugin.check(&app).await?;
    }
    let model = Selection::Model {
        id: w.model,
        tools: w.tools,
    };
    let mut connections = vec![model];
    if !w.project_id.is_empty() {
        connections.push(Selection::Source(Source {
            org: w.org,
            project: w.project,
            project_id: w.project_id,
            environment: w.environment,
        }));
    }
    if !w.github_owner.is_empty() {
        connections.push(Selection::App(Target::Github(w.github_owner)));
    }
    if !w.linear_scope.is_empty() {
        connections.push(Selection::App(Target::Shared(w.linear_scope)));
    }
    if !w.datadog_site.is_empty() {
        connections.push(Selection::App(Target::Datadog(w.datadog_site)));
    }
    for connection in connections {
        if req.plugin.is_some() && (active || !matches!(connection, Selection::Model { .. })) {
            continue;
        }
        if add.is_some_and(|name| name != connection.provider().name()) {
            continue;
        }
        let key = Zeroizing::new(secret(&app, connection.provider().name()).await?);
        connection.retest(&app, &key).await?;
    }
    let verified = channel(&app, &req.channel).await?;
    let session = auth::require(&app, &headers, true).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    let saved = sqlx::query_as::<_, Workspace>(
        "UPDATE workspace SET active=true, channel=$4, pending_sources=$5,
             reply_mode=$6,
             revision=revision+1, scope_revision=scope_revision+1
         WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
    )
    .bind(&w.team_id)
    .bind(w.generation)
    .bind(w.revision)
    .bind(&req.channel)
    .bind(&w.pending_sources)
    .bind(&mode)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(stale)?;
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
        VALUES($1,$2,$3,$4,true,$5,$6,$7) ON CONFLICT(team_id,generation,channel)
        DO UPDATE SET active=true,name=excluded.name,scope_revision=excluded.scope_revision,
        reply_mode=excluded.reply_mode,pending_sources=excluded.pending_sources")
        .bind(&saved.team_id).bind(saved.generation).bind(&saved.channel).bind(verified.name)
        .bind(saved.scope_revision).bind(&saved.reply_mode).bind(&saved.pending_sources).execute(&mut *tx).await?;
    if active {
        sqlx::query("UPDATE channel_grants SET scope_revision=$4 WHERE team_id=$1 AND generation=$2 AND channel=$3 AND origin='plugin' AND scope_revision=$5")
            .bind(&saved.team_id).bind(saved.generation).bind(&saved.channel).bind(saved.scope_revision).bind(old_scope).execute(&mut *tx).await?;
    }
    if let Some(plugin) = &req.plugin {
        plugin.grant(&mut tx, &saved).await?;
    }
    let action = req
        .plugin
        .as_ref()
        .map(|p| p.id.as_str())
        .or(add)
        .map(|p| format!("settings.share.{p}"))
        .unwrap_or_else(|| "settings.activate".to_owned());
    audit(&mut tx, &w.team_id, &session.actor, &action).await?;
    tx.commit().await?;
    response(&app, &saved).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Disconnect {
    provider: Provider,
    revision: i64,
}

async fn disconnect(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Disconnect>,
) -> Response {
    let admin = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    if !matches!(
        req.provider,
        Provider::Shared | Provider::Datadog | Provider::Sentry | Provider::Github
    ) {
        return Err(ApiError::bad("Only optional connections can be removed."));
    }
    let provider = req.provider.name();
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    let saved = remove_connection(&app, &mut tx, &admin.actor, req.revision, provider).await?;
    tx.commit().await?;
    response(&app, &saved).await
}

async fn pause_all(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    w: &Workspace,
) -> Result<(), ApiError> {
    sqlx::query("UPDATE channel_settings SET active=false WHERE team_id=$1 AND generation=$2")
        .bind(&w.team_id)
        .bind(w.generation)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelPause {
    channel: String,
    revision: i64,
}

async fn pause_channel(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<ChannelPause>,
) -> Response {
    let session = auth::require_pause(&app, &headers).await?;
    let req = parse(body)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    let saved = deactivate(&app, &mut tx, &req.channel, Some(req.revision))
        .await?
        .ok_or_else(stale)?;
    audit(
        &mut tx,
        &saved.team_id,
        &session.actor,
        &format!("settings.pause.{}", req.channel),
    )
    .await?;
    tx.commit().await?;
    response(&app, &saved).await
}

// Serialize with activation and credential rotation. Keep workspace.active as
// the global emergency gate and its channel as the dashboard's default tab.
pub(crate) async fn deactivate(
    app: &App,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    channel: &str,
    revision: Option<i64>,
) -> Result<Option<Workspace>, ApiError> {
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let current: i64 = sqlx::query_scalar(
        "SELECT revision FROM workspace WHERE team_id=$1 AND generation=$2 FOR UPDATE",
    )
    .bind(team)
    .bind(generation)
    .fetch_one(&mut **tx)
    .await?;
    if revision.is_some_and(|r| r != current) {
        return Err(stale());
    }
    let changed=sqlx::query("UPDATE channel_settings SET active=false WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active")
        .bind(team).bind(generation).bind(channel).execute(&mut **tx).await?;
    if changed.rows_affected() == 0 {
        return Ok(None);
    }
    let saved=sqlx::query_as::<_,Workspace>("WITH remaining AS
        (SELECT * FROM channel_settings WHERE team_id=$1 AND generation=$2 AND active ORDER BY scope_revision DESC LIMIT 1)
        UPDATE workspace SET active=EXISTS(SELECT FROM remaining),revision=revision+1,
            channel=COALESCE((SELECT channel FROM remaining),channel),
            pending_sources=COALESCE((SELECT pending_sources FROM remaining),pending_sources),
            reply_mode=COALESCE((SELECT reply_mode FROM remaining),reply_mode)
        WHERE team_id=$1 AND generation=$2 RETURNING *")
        .bind(team).bind(generation).fetch_one(&mut **tx).await?;
    Ok(Some(saved))
}

async fn pause(State(app): State<App>, headers: HeaderMap) -> Response {
    let session = auth::require_pause(&app, &headers).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    let saved = sqlx::query_as::<_, Workspace>(
        "UPDATE workspace SET active=false, revision=revision+1, scope_revision=scope_revision+1
         WHERE team_id=$1 AND generation=$2 RETURNING *",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&mut *tx)
    .await?;
    pause_all(&mut tx, &saved).await?;
    audit(&mut tx, &saved.team_id, &session.actor, "settings.pause").await?;
    tx.commit().await?;
    response(&app, &saved).await
}

#[cfg(test)]
mod tests;

pub(crate) async fn remove_connection(
    app: &App,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &str,
    revision: i64,
    provider: &str,
) -> Result<Workspace, ApiError> {
    if provider != connection::id() && !matches!(provider, "sentry" | "datadog" | "github") {
        return Err(stale());
    }
    let saved = sqlx::query_as::<_, Workspace>(
        "UPDATE workspace SET
        org=CASE WHEN $4='sentry' THEN '' ELSE org END,
        project=CASE WHEN $4='sentry' THEN '' ELSE project END,
        project_id=CASE WHEN $4='sentry' THEN '' ELSE project_id END,
        environment=CASE WHEN $4='sentry' THEN '' ELSE environment END,
        sentry_key_revision=CASE WHEN $4='sentry' THEN 0 ELSE sentry_key_revision END,
        github_owner=CASE WHEN $4='github' THEN '' ELSE github_owner END,
        github_key_revision=CASE WHEN $4='github' THEN 0 ELSE github_key_revision END,
        linear_oauth=CASE WHEN $4=$5 THEN false ELSE linear_oauth END,
        linear_writes=CASE WHEN $4=$5 THEN false ELSE linear_writes END,
        linear_scope=CASE WHEN $4=$5 THEN '' ELSE linear_scope END,
        datadog_site=CASE WHEN $4='datadog' THEN '' ELSE datadog_site END,
        linear_key_revision=CASE WHEN $4=$5 THEN 0 ELSE linear_key_revision END,
        datadog_key_revision=CASE WHEN $4='datadog' THEN 0 ELSE datadog_key_revision END,
        active=active AND NOT EXISTS(SELECT 1 FROM channel_settings s WHERE s.team_id=$1 AND s.generation=$2
           AND s.active AND NOT ($4=ANY(s.pending_sources))),
        scope_revision=scope_revision+($4<>ALL(pending_sources))::int,
        pending_sources=array_remove(pending_sources,$4), revision=revision+1
        WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(revision)
    .bind(provider)
    .bind(connection::id())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(stale)?;
    sqlx::query("UPDATE channel_settings SET active=active AND $4, pending_sources=array_remove(pending_sources,$3)
        WHERE team_id=$1 AND generation=$2").bind(&saved.team_id).bind(saved.generation).bind(provider).bind(saved.active).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM connection_credentials WHERE team_id=$1 AND provider=$2")
        .bind(&saved.team_id)
        .bind(provider)
        .execute(&mut **tx)
        .await?;
    audit(
        tx,
        &saved.team_id,
        actor,
        &format!("settings.disconnect.{provider}"),
    )
    .await?;
    Ok(saved)
}
pub(crate) async fn test_saved(app: &App, w: &Workspace, provider: &str) -> bool {
    let selection = match provider {
        "openrouter" => Selection::Model {
            id: w.model.clone(),
            tools: w.tools,
        },
        "sentry" => Selection::Source(Source {
            org: w.org.clone(),
            project: w.project.clone(),
            project_id: w.project_id.clone(),
            environment: w.environment.clone(),
        }),
        "github" => Selection::App(Target::Github(w.github_owner.clone())),
        id if id == connection::id() => Selection::App(Target::Shared(w.linear_scope.clone())),
        "datadog" => Selection::App(Target::Datadog(w.datadog_site.clone())),
        _ => return false,
    };
    let start = std::time::Instant::now();
    let Ok(key) = run_secret(app, provider, w.scope_revision).await else {
        crate::diag::connection_outcome("connection.retest", provider, start, Some("missing"));
        return false;
    };
    let result = selection.retest(app, &key).await;
    crate::diag::connection("connection.retest", provider, start, &result);
    result.is_ok()
}
