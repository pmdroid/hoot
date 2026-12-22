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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{ApiError, App, Config, Source, Workspace, audit, auth, policy, workspace};

pub(crate) mod approvals;
mod apps;
pub(crate) mod credentials;
pub(crate) mod grants;
mod installed;
mod native_mcp;
mod native_mcp_approvals;
pub(crate) mod native_mcp_channel;
mod native_mcp_oauth;
mod oauth;
mod personal_grants;
pub(crate) mod personal_oauth;
pub(crate) mod rekey;
#[cfg(test)]
pub(crate) use oauth::expire_fixture as expire_oauth_fixture;
pub(crate) use oauth::{AuthorizationFailure as OAuthAuthorizationFailure, RefreshRejected};
pub(crate) use personal_oauth::PersonalOAuthConfig;
pub mod setup;
mod vault;
// The legacy schema has one site-scoped key pair. Keep the slot bound
// to the independent approval even when its plugin is omitted.
pub(crate) fn regional_id() -> &'static str {
    let mut ids = crate::broker::approvals()
        .plugins
        .iter()
        .filter(|(_, approval)| !approval.legacy_fields.is_empty())
        .map(|(id, _)| id.as_str());
    let id = ids.next().unwrap_or_default();
    assert!(ids.next().is_none(), "ambiguous regional credential slot");
    id
}

pub fn routes() -> Router<App> {
    let mut routes = Router::new();
    let id = connection::id();
    if connection::scope().is_ok() && credentials::oauth(id).is_ok() {
        routes = routes
            .route(&format!("/api/{id}/authorize"), post(oauth::start))
            .route(&format!("/auth/{id}/callback"), get(oauth::callback));
    }
    routes
        .route(
            "/api/me/plugins/{provider}/authorize",
            post(personal_oauth::start),
        )
        .route(
            "/auth/me/plugins/{provider}/callback",
            get(personal_oauth::callback),
        )
        .route("/api/github/authorize", post(oauth::github_start))
        .route("/auth/github/callback", get(oauth::github_callback))
        .route("/api/plugins/{plugin}/authorize", post(grants::start))
        .route("/auth/plugins/{plugin}/callback", get(grants::callback))
        .route("/api/settings", get(settings))
        .route(
            "/api/settings/independent-review",
            post(save_independent_review),
        )
        .route(
            "/api/settings/channel-defaults",
            post(save_channel_defaults),
        )
        .route("/api/apps", get(apps::list))
        .merge(native_mcp::routes())
        .merge(native_mcp_channel::routes())
        .merge(native_mcp_approvals::routes())
        .merge(native_mcp_oauth::routes())
        .route("/api/channel", post(preview))
        .route("/api/channel/actions", post(approvals::configure))
        .route("/api/models", post(models))
        .route("/api/image-models", post(image_models))
        .route("/api/settings/image-model", post(save_image_model))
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelDefaults {
    revision: i64,
    mode: String,
    mode_locked: bool,
}

async fn save_channel_defaults(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<ChannelDefaults>,
) -> Response {
    let admin = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    if !matches!(
        req.mode.as_str(),
        "mentions" | "smart_sleeping" | "smart" | "every_conversation"
    ) {
        return Err(ApiError::bad("Invalid default participation mode."));
    }
    let w = workspace(&app).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    let saved = sqlx::query_as::<_, Workspace>(
        "UPDATE workspace SET new_channel_mode=$4,new_channel_mode_locked=$5,revision=revision+1
         WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
    )
    .bind(&w.team_id)
    .bind(w.generation)
    .bind(req.revision)
    .bind(req.mode)
    .bind(req.mode_locked)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(stale)?;
    audit(
        &mut tx,
        &w.team_id,
        &admin.actor,
        "settings.channel_defaults",
    )
    .await?;
    tx.commit().await?;
    response(&app, &saved).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndependentReview {
    revision: i64,
    mode: ReviewMode,
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReviewMode {
    Inherit,
    Off,
    Selected,
}

async fn save_independent_review(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<IndependentReview>,
) -> Response {
    let admin = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let w = workspace(&app).await?;
    if w.revision != req.revision {
        return Err(stale());
    }
    let chosen = match (req.mode, req.model.as_deref()) {
        (ReviewMode::Inherit, None) => None,
        (ReviewMode::Off, None) => Some(""),
        (ReviewMode::Selected, Some(model)) if crate::providers::openrouter::valid_model(model) => {
            if w.model.is_empty() || model == w.model {
                return Err(ApiError::bad(
                    "Choose a reviewer different from the saved chat model.",
                ));
            }
            let key = key_for(&app, Provider::OpenRouter, None).await?;
            if !app
                .providers
                .models(&key)
                .await
                .map_err(|_| ApiError::bad("Cannot load the OpenRouter catalog."))?
                .into_iter()
                .any(|candidate| candidate.chat && candidate.id == model)
            {
                return Err(ApiError::bad(
                    "Choose a reviewer from the available chat models.",
                ));
            }
            Some(model)
        }
        _ => return Err(ApiError::bad("Invalid independent review settings.")),
    };
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    let saved = sqlx::query_as::<_, Workspace>(
        "UPDATE workspace SET review_model_override=$4,revision=revision+1
         WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
    )
    .bind(&w.team_id)
    .bind(w.generation)
    .bind(req.revision)
    .bind(chosen)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(stale)?;
    audit(
        &mut tx,
        &w.team_id,
        &admin.actor,
        "settings.independent_review",
    )
    .await?;
    tx.commit().await?;
    response(&app, &saved).await
}

/// The image models an admin may pick: those that fit Hoot's one fixed
/// request. Reads OpenRouter's public listing with the saved key and makes
/// no paid request.
async fn image_models(State(app): State<App>, headers: HeaderMap) -> Response {
    auth::require(&app, &headers, true).await?;
    let key = key_for(&app, Provider::OpenRouter, None).await?;
    let models = app.providers.image_models(&key).await.map_err(|_| {
        ApiError::bad("Cannot load OpenRouter image models. Check the API key and retry.")
    })?;
    Ok(Json(json!({ "models": models })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageModelChange {
    revision: i64,
    /// `None` turns image generation off for the whole workspace.
    model: Option<String>,
}

/// Pick or clear the workspace's image model. Picking one tests it without
/// spending: the model must fit the fixed request, and it needs a route
/// whose listed price for one picture is within the price cap.
async fn save_image_model(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<ImageModelChange>,
) -> Response {
    let admin = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let w = workspace(&app).await?;
    if w.revision != req.revision {
        return Err(stale());
    }
    let chosen = match req.model.as_deref() {
        None => "",
        Some(model) if crate::providers::openrouter::images::valid_model(model) => {
            let key = key_for(&app, Provider::OpenRouter, None).await?;
            if !app
                .providers
                .image_models(&key)
                .await
                .map_err(|_| ApiError::bad("Cannot load the OpenRouter image catalog."))?
                .into_iter()
                .any(|candidate| candidate.id == model)
            {
                return Err(ApiError::bad(
                    "Choose an image model from the available list.",
                ));
            }
            // The longest prompt, so the listed price is the most a request costs.
            let route = app
                .providers
                .image_route(&key, model, crate::images::MAX_PROMPT * 4)
                .await
                .map_err(|_| {
                    ApiError::bad(
                        "This model has no route with a price Hoot can check before a request. Choose another.",
                    )
                })?;
            if route.micro_usd > app.config.limits.image_price_cap() {
                return Err(ApiError::bad(
                    "This model's listed price for one picture is above the price cap. Choose another, or raise HOOT_IMAGE_MICRO_USD.",
                ));
            }
            model
        }
        Some(_) => return Err(ApiError::bad("Invalid image model.")),
    };
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    let saved = sqlx::query_as::<_, Workspace>(
        "UPDATE workspace SET image_model=$4,revision=revision+1
         WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
    )
    .bind(&w.team_id)
    .bind(w.generation)
    .bind(req.revision)
    .bind(chosen)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(stale)?;
    audit(&mut tx, &w.team_id, &admin.actor, "settings.image_model").await?;
    tx.commit().await?;
    response(&app, &saved).await
}

async fn response(app: &App, w: &Workspace) -> Response {
    let override_model = crate::review::model_override(app).await?;
    let operator_model = app.config.review_model.as_deref();
    let review_model =
        crate::review::selected_model(override_model.as_deref(), operator_model, &w.model);
    let channels:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',channel,'name',name,'active',active,'reply_mode',reply_mode,'pending_sources',pending_sources,'lock_mode',lock_mode,'lock_instructions',lock_instructions)
        FROM channel_settings WHERE team_id=$1 AND generation=$2 ORDER BY name,channel")
        .bind(&w.team_id).bind(w.generation).fetch_all(&app.db).await?;
    let plugins: Vec<_> = crate::registry::dashboard::installed_apps(app)
        .await?
        .into_iter()
        .filter(|p| p["state"] == "enabled")
        .map(|p| {
            json!({
                "plugin": p["plugin"], "name": p["name"], "icon":p["icon"], "revision": p["revision"],
                "connection": p["connection"], "channels": p["channels"],
                "write_channels": p["write_channels"], "writes": p["writes"], "oauth": p["oauth"]
            })
        })
        .collect();
    let forms = credentials::forms(app).await?;
    let workspace_guidance = crate::channels::workspace_guidance_json(app).await?;
    let workspace_network = crate::channels::workspace_network_json(app).await?;
    let configured = |id: &str| {
        forms
            .iter()
            .any(|form| form["id"] == id && form["source"] != "none")
    };
    Ok(Json(json!({
        "credential_forms":forms,
        "workspace_guidance": workspace_guidance,
        "channel_defaults": {"mode": w.new_channel_mode, "mode_locked": w.new_channel_mode_locked},
        "runtime_policy": {
            "thread_retention_days": app.config.threads.days,
            "diagnostic_filter": crate::telemetry::effective_filter().1
        },
        "slack_working_scope_missing": app.slack.working_scope_missing(),
        "workspace_network": workspace_network,
        "network_policy": workspace_network,
        "plugins":plugins,
        "channels":channels,
        "revision": w.revision,
        "active": w.active,
        "pending_sources":w.pending_sources,
        "channel": (!w.channel.is_empty()).then_some(&w.channel),
        "openrouter": (!w.model.is_empty()).then(|| json!({
            "model": w.model,
            "tools": w.tools,
            "review_model": review_model,
        })),
        "independent_review": {
            "mode": match override_model.as_deref() { None => "inherit", Some("") => "off", _ => "selected" },
            "model": override_model.as_deref().filter(|model| !model.is_empty()),
            "effective_model": review_model,
            "default_model": operator_model,
        },
        "image_generation": {
            "model": crate::images::model(app).await,
            "price_cap_micro_usd": app.config.limits.image_price_cap(),
            "per_channel_per_day": app.config.limits.images_per_day(),
        },
        "github_app_available":configured("github_app"),
        "github_oauth_available": configured("github_oauth"),
        "github":(!w.github_owner.is_empty()).then_some(&w.github_owner),
        "reply_mode":w.reply_mode,
        (regional_id()): (app.tools.registry.get(regional_id()).is_ok() && !w.datadog_site.is_empty()).then_some(&w.datadog_site),
        "sentry": (!w.project_id.is_empty()).then(|| json!({
            "org": w.org,
            "project": w.project,
            "environment": w.environment,
        })),
    })))
}

async fn settings(State(app): State<App>, headers: HeaderMap) -> Response {
    auth::require_read(&app, &headers).await?;
    response(&app, &workspace(&app).await?).await
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
enum Provider {
    OpenRouter,
    Sentry,
    Shared,
    Regional,
    Github,
}

impl TryFrom<String> for Provider {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        [
            Self::OpenRouter,
            Self::Sentry,
            Self::Shared,
            Self::Regional,
            Self::Github,
        ]
        .into_iter()
        .find(|p| p.name() == value && !value.is_empty())
        .ok_or("unknown provider")
    }
}

impl Provider {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Sentry => "sentry",
            Self::Shared => connection::id(),
            Self::Github => "github",
            Self::Regional => regional_id(),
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

#[cfg(test)]
pub(crate) async fn fixture_connection(app: &App, provider: &str) -> anyhow::Result<()> {
    let b = Bundle::seal(&app.config, provider, 1, "active", "fixture-key")?;
    sqlx::query("INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext) VALUES ($1,$2,1,$3,$4,$5)")
        .bind(&app.config.team_id).bind(provider).bind(b.key_id).bind(b.nonce).bind(b.ciphertext).execute(&app.db).await?;
    Ok(())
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
        let sealing = config.sealing_key();
        let aad = Self::context(&config.team_id, provider, revision, sealing.id(), purpose)?;
        let (nonce, ciphertext) = sealing
            .seal(&aad, key.as_bytes())
            .map_err(|_| anyhow!("credential encryption failed"))?;
        Ok(Self {
            key_id: sealing.id().to_owned(),
            revision,
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }

    fn open(&self, config: &Config, provider: &str, purpose: &str) -> anyhow::Result<String> {
        // The stored ID selects the key, so values sealed before a rotation
        // keep opening until `hoot rekey` has moved them.
        let key = config.opening_key(&self.key_id)?;
        ensure!(self.nonce.len() == 24, "invalid credential nonce");
        let aad = Self::context(
            &config.team_id,
            provider,
            self.revision,
            &self.key_id,
            purpose,
        )?;
        let bytes = key
            .open(&self.nonce, &aad, &self.ciphertext)
            .ok_or_else(|| anyhow!("credential authentication failed"))?;
        String::from_utf8(bytes.to_vec()).map_err(|_| anyhow!("invalid credential encoding"))
    }

    /// The same value under the current key, or `None` when it already is.
    fn resealed(
        &self,
        config: &Config,
        provider: &str,
        purpose: &str,
    ) -> anyhow::Result<Option<Self>> {
        if self.key_id == config.key_id {
            // Still authenticate, so the report counts only rows that open.
            self.open(config, provider, purpose)?;
            return Ok(None);
        }
        let plain = Zeroizing::new(self.open(config, provider, purpose)?);
        Self::seal(config, provider, self.revision, purpose, &plain).map(Some)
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

pub(crate) async fn check_revision(app: &App, grant: &crate::Grant) -> anyhow::Result<()> {
    ensure!(
        stored_bundle(app, &grant.plugin, None).await?.revision == grant.revision,
        "connection changed"
    );
    Ok(())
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
                    WHEN 'github' THEN w.github_key_revision WHEN $5 THEN w.linear_key_revision WHEN $8 THEN w.datadog_key_revision END",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(provider)
    .bind(scope)
    .bind(connection::id())
    .bind(resource)
    .bind(if write {"write"}else{"read"})
    .bind(regional_id())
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
        (regional_id(), !w.datadog_site.is_empty()),
    ]
    .into_iter()
    // A legacy slot whose bundled plugin was retired has no provider ID;
    // its stored columns and credential stay untouched and unused.
    .filter(|(provider, _)| !provider.is_empty())
    {
        // A retired bundle's stored key is the admin's to uninstall, and an
        // uninstall leaves its legacy workspace columns behind.
        if crate::registry::retired::retired(provider).is_some() {
            continue;
        }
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
                crate::broker::connection::validate(&raw)?;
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
    Regional(String),
}

impl Selection {
    fn provider(&self) -> Provider {
        match self {
            Self::Model { .. } => Provider::OpenRouter,
            Self::Source(_) => Provider::Sentry,
            Self::App(Target::Shared(_)) => Provider::Shared,
            Self::App(Target::Github(_)) => Provider::Github,
            Self::Regional(_) => Provider::Regional,
        }
    }

    async fn retest(&self, app: &App, key: &str) -> Result<(), ApiError> {
        let matches = match self {
            Self::Regional(site) => {
                return Box::pin(grants::test_keys(app, regional_id(), key, site))
                    .await
                    .map_err(|_| ApiError::bad("Check the selected site and both keys."));
            }
            Self::App(target) => {
                if !target.valid() {
                    return Err(ApiError::bad("Check the connection scope."));
                }
                if matches!(target, Target::Github(_)) {
                    return app
                        .providers
                        .read_external(key, target, None)
                        .await
                        .map(|_| ())
                        .map_err(|_| ApiError::bad("Check the installation and resource access."));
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
            Self::Model { id, tools } => verify_model(app, key, id).await?.tools == *tools,
            Self::Source(source) => verify_source(app, key, source).await? == source.project_id,
        };
        if !matches {
            return Err(stale());
        }
        Ok(())
    }
}

async fn verify_model(app: &App, key: &str, model_id: &str) -> Result<crate::Model, ApiError> {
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
    Ok(model)
}

// Compatibility bridge for the old Apps form until generated setup is active.
async fn candidate_read(
    app: &App,
    provider: &str,
    key: &str,
    operation: &str,
    args: Value,
) -> anyhow::Result<Value> {
    let broker = crate::broker::Broker::new(
        app.tools.registry.clone(),
        std::sync::Arc::new(grants::PgStore(app.clone())),
        app.egress.clone(),
    );
    #[cfg(test)]
    let broker = match &app.tools.endpoint {
        Some(url) => broker.with_rewrite(url),
        None => broker,
    };
    Ok(broker
        .scoped_read(provider, operation, args, None, key)
        .await?
        .data)
}

async fn verify_source(app: &App, key: &str, source: &Source) -> Result<String, ApiError> {
    let result = candidate_read(app, Provider::Sentry.name(), key, "verify", json!(source))
        .await
        .map_err(|_| {
            ApiError::bad("Cannot verify issue access. Check the saved connection and scope.")
        })?;
    field(result["project_id"].as_str().map(str::to_owned))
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
    let mut smart = None;
    let selection = match req.provider {
        Provider::Github => unreachable!(),
        Provider::Shared | Provider::Regional => {
            let selection = if req.provider == Provider::Shared {
                if req.target.is_some() {
                    return Err(ApiError::bad(
                        "Refresh Hoot to review workspace access before connecting.",
                    ));
                }
                Selection::App(Target::Shared(connection::scope()?))
            } else {
                Selection::Regional(field(req.target)?)
            };
            selection.retest(&app, &key).await?;
            selection
        }
        Provider::OpenRouter => {
            let id = field(req.model)?;
            let model = verify_model(&app, &key, &id).await?;
            // Smart is optional. A failed probe must not block mentions-only installations.
            smart = Some(matches!(
                tokio::time::timeout(
                    Duration::from_secs(12),
                    app.providers.test_smart(&key, &model)
                )
                .await,
                Ok(Ok(()))
            ));
            Selection::Model {
                id,
                tools: model.tools,
            }
        }
        Provider::Sentry => {
            let args = json!({"target":req.target,"org":req.org,"project":req.project,"environment":req.environment});
            let result=candidate_read(&app,req.provider.name(),&key,"configure",args).await
                .map_err(|_|ApiError::bad("Cannot verify Sentry access. Check the token, organization, project and environment."))?;
            if result.get("choose").is_some() {
                return Ok(Json(result));
            }
            Selection::Source(
                serde_json::from_value(result)
                    .map_err(|_| ApiError::bad("Invalid connection scope."))?,
            )
        }
    };
    let id = Uuid::new_v4();
    let mut reply = json!({"test_id":id, "expires_in":TEST_TTL.as_secs()});
    if let Selection::Model { tools, .. } = &selection {
        reply["tools"] = json!(tools);
        reply["smart"] = json!(smart);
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
        Selection::Regional(site) => site != &w.datadog_site,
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
        Selection::App(Target::Shared(target) | Target::Github(target)) | Selection::Regional(target)=>{
            sqlx::query_as::<_,Workspace>("UPDATE workspace SET
            github_owner=CASE WHEN $4='github' THEN $5 ELSE github_owner END,
            github_key_revision=CASE WHEN $4='github' THEN revision+1 ELSE github_key_revision END,
            linear_oauth=CASE WHEN $4=$10 THEN $7 ELSE linear_oauth END,
            linear_writes=CASE WHEN $4=$10 THEN $6 ELSE linear_writes END,
            linear_scope=CASE WHEN $4=$10 THEN $5 ELSE linear_scope END,
            datadog_site=CASE WHEN $4=$11 THEN $5 ELSE datadog_site END,
            linear_key_revision=CASE WHEN $4=$10 THEN revision+1 ELSE linear_key_revision END,
            datadog_key_revision=CASE WHEN $4=$11 THEN revision+1 ELSE datadog_key_revision END,
            revision=revision+1,active=$8, pending_sources=$9,scope_revision=scope_revision+(NOT $8)::int
            WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *")
            .bind(&w.team_id).bind(w.generation).bind(w.revision).bind(provider).bind(target).bind(writes).bind(oauth).bind(w.active && !pause).bind(&pending).bind(connection::id()).bind(regional_id()).fetch_optional(&mut *tx).await?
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
            nonce=excluded.nonce, ciphertext=excluded.ciphertext, needs_reconnect=false",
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
    #[serde(default)]
    plugins: Vec<installed::Selection>,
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
            id if id == regional_id() => w.datadog_site.clear(),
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
    // Apps can edit a single grant. Activation can opt into multiple
    // installed plugins alongside an explicit list of bundled sources.
    let plugins = match req.plugin {
        Some(plugin) if req.plugins.is_empty() && req.sources.is_none() => vec![plugin],
        None if req.plugins.is_empty() || (!active && req.sources.is_some()) => req.plugins,
        _ => return Err(stale()),
    };
    let mut ids = std::collections::HashSet::new();
    if req.revision != w.revision
        || plugins
            .iter()
            .any(|p| (!active && p.disabled()) || !ids.insert(&p.id))
        || (plugins.is_empty() && active != add.is_some())
        || (!plugins.is_empty() && add.is_some())
    {
        return Err(stale());
    }
    let default_mode_locked = w.new_channel_mode_locked;
    let (_, mode, pending, old_scope) =
        channel_state.unwrap_or_else(|| (false, w.new_channel_mode.clone(), vec![], 0));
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
        if let Some(selected) = req.sources.or_else(|| (!plugins.is_empty()).then(Vec::new)) {
            for (provider, connected) in [
                (Provider::Sentry, !w.project_id.is_empty()),
                (Provider::Shared, !w.linear_scope.is_empty()),
                (Provider::Regional, !w.datadog_site.is_empty()),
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
        || (plugins.is_empty()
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
    for plugin in &plugins {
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
    // Skip the legacy paired slot once no bundled plugin declares it.
    if !w.linear_scope.is_empty() && connection::scope().is_ok() {
        connections.push(Selection::App(Target::Shared(w.linear_scope)));
    }
    if !w.datadog_site.is_empty() {
        connections.push(Selection::Regional(w.datadog_site));
    }
    for connection in connections {
        if active && !plugins.is_empty() {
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
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources,lock_mode,lock_instructions,last_engagement_at)
        VALUES($1,$2,$3,$4,true,$5,$6,$7,$8,false,clock_timestamp()) ON CONFLICT(team_id,generation,channel)
        DO UPDATE SET active=true,name=excluded.name,scope_revision=excluded.scope_revision,
        reply_mode=excluded.reply_mode,pending_sources=excluded.pending_sources")
        .bind(&saved.team_id).bind(saved.generation).bind(&saved.channel).bind(verified.name)
        .bind(saved.scope_revision).bind(&saved.reply_mode).bind(&saved.pending_sources)
        .bind(default_mode_locked).execute(&mut *tx).await?;
    if active {
        sqlx::query("UPDATE channel_grants SET scope_revision=$4 WHERE team_id=$1 AND generation=$2 AND channel=$3 AND origin='plugin' AND scope_revision=$5")
            .bind(&saved.team_id).bind(saved.generation).bind(&saved.channel).bind(saved.scope_revision).bind(old_scope).execute(&mut *tx).await?;
    }
    for plugin in &plugins {
        plugin.grant(&app, &mut tx, &saved).await?;
        audit(
            &mut tx,
            &w.team_id,
            &session.actor,
            &format!("settings.share.{}", plugin.id),
        )
        .await?;
    }
    if plugins.is_empty() || !active {
        let action = add
            .map(|p| format!("settings.share.{p}"))
            .unwrap_or_else(|| "settings.activate".to_owned());
        audit(&mut tx, &w.team_id, &session.actor, &action).await?;
    }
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
        Provider::Shared | Provider::Regional | Provider::Sentry | Provider::Github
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
    if provider != connection::id()
        && provider != regional_id()
        && !matches!(provider, "sentry" | "github")
    {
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
        datadog_site=CASE WHEN $4=$6 THEN '' ELSE datadog_site END,
        linear_key_revision=CASE WHEN $4=$5 THEN 0 ELSE linear_key_revision END,
        datadog_key_revision=CASE WHEN $4=$6 THEN 0 ELSE datadog_key_revision END,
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
    .bind(regional_id())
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
        id if id == regional_id() => Selection::Regional(w.datadog_site.clone()),
        id if id == connection::id() => Selection::App(Target::Shared(w.linear_scope.clone())),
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
