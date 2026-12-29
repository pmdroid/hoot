//! Browser-bound Slack login and workspace-scoped dashboard roles.
use crate::{ApiError, App, Member, audit};
use axum::{
    Json, Router,
    extract::{ConnectInfo, MatchedPath, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use std::net::SocketAddr;
use url::Url;

mod throttle;
pub(crate) use throttle::SignIn;

const LOGIN_COOKIE: &str = "__Host-hoot-login";
const SESSION_COOKIE: &str = "__Host-hoot-session";

pub fn routes() -> Router<App> {
    Router::new()
        .route("/auth/slack", get(start))
        .route("/auth/slack/callback", get(callback))
        .route("/api/session", get(current))
        .route("/api/member/{id}", get(preview))
        .route("/api/claim", post(claim))
        .route("/api/admins", post(change_admin))
        .route("/api/logout", post(logout))
}

pub(crate) fn random_token() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn digest(purpose: &str, token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(format!("{purpose}:{token}")))
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|raw| raw.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, val)| (key == name && val.len() == 43).then_some(val))
}

pub(crate) fn set_cookie(response: &mut Response, name: &str, token: &str, seconds: u32) {
    let value =
        format!("{name}={token}; Path=/; Max-Age={seconds}; Secure; HttpOnly; SameSite=Lax");
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&value)
            .expect("cookie consists of static fields and URL-safe base64"),
    );
}

#[derive(Deserialize, Default)]
struct SignInParams {
    preview: Option<String>,
}
async fn start(
    State(app): State<App>,
    Query(params): Query<SignInParams>,
) -> Result<Response, ApiError> {
    let cfg = &app.config;
    let browser = random_token();
    let state = random_token();
    let nonce = match params.preview {
        None => random_token(),
        Some(value) => app.previews.nonce(&value).ok_or_else(ApiError::forbidden)?,
    };
    // Expired challenges and sessions are removed by `cleanup`, not here.
    sqlx::query(
        "INSERT INTO dashboard_login(challenge, nonce, team_id, generation) VALUES($1,$2,$3,$4)",
    )
    .bind(digest(&browser, &state))
    .bind(&nonce)
    .bind(&cfg.team_id)
    .bind(cfg.generation)
    .execute(&app.db)
    .await?;
    let mut login =
        Url::parse("https://slack.com/openid/connect/authorize").expect("fixed Slack URL");
    login.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", cfg.client_id.as_str()),
        ("scope", "openid profile"),
        ("team", &cfg.team_id),
        ("state", &state),
        ("nonce", &nonce),
        (
            "redirect_uri",
            &format!("{}/auth/slack/callback", cfg.public_url),
        ),
    ]);
    let mut response = Redirect::to(login.as_str()).into_response();
    set_cookie(&mut response, LOGIN_COOKIE, &browser, 300);
    Ok(response)
}

#[derive(Deserialize)]
struct Callback {
    code: Option<String>,
    error: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    ok: bool,
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    id_token: String,
    error: Option<String>,
}

#[derive(Deserialize, PartialEq)]
struct Identity {
    sub: String,
    #[serde(rename = "https://slack.com/team_id")]
    team: String,
    #[serde(rename = "https://slack.com/user_id")]
    user: String,
}

#[derive(Deserialize)]
struct Claims {
    #[serde(flatten)]
    identity: Identity,
    nonce: String,
    iat: i64,
    aud: String,
    at_hash: Option<String>,
}

#[derive(Deserialize)]
struct UserInfo {
    ok: bool,
    #[serde(flatten)]
    identity: Identity,
    #[serde(rename = "https://slack.com/team_name")]
    team_name: Option<String>,
}

fn verify_token(
    token: &TokenResponse,
    keys: &JwkSet,
    client: &str,
    team: &str,
    nonce: &str,
) -> anyhow::Result<Identity> {
    let header = decode_header(&token.id_token)?;
    let kid = header
        .kid
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing key id"))?;
    let jwk = keys
        .find(kid)
        .ok_or_else(|| anyhow::anyhow!("unknown Slack key"))?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&["https://slack.com"]);
    validation.set_audience(&[client]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = 0;
    validation.validate_nbf = true;
    let claims =
        decode::<Claims>(&token.id_token, &DecodingKey::from_jwk(jwk)?, &validation)?.claims;
    let now = Utc::now().timestamp();
    anyhow::ensure!(
        token.ok
            && !token.access_token.is_empty()
            && claims.aud == client
            && (now - 300..=now + 30).contains(&claims.iat),
        "invalid OIDC response"
    );
    anyhow::ensure!(claims.nonce == nonce, "nonce mismatch");
    if let Some(hash) = claims.at_hash {
        let value = Sha256::digest(token.access_token.as_bytes());
        anyhow::ensure!(
            hash == URL_SAFE_NO_PAD.encode(&value[..16]),
            "token mismatch"
        );
    }
    let id = claims.identity;
    anyhow::ensure!(
        id.team == team && valid_id(&id.user) && !id.sub.trim().is_empty(),
        "invalid Slack identity"
    );
    Ok(id)
}

// An OIDC subject is opaque. Match both identifiers independently across
// the signed token and userInfo, then use Slack's member ID with users.info.
fn verified_actor(signed: Identity, info: UserInfo) -> anyhow::Result<(String, String)> {
    anyhow::ensure!(
        info.ok && info.identity == signed,
        "invalid Slack user info"
    );
    Ok((signed.user, info.team_name.unwrap_or(signed.team)))
}

fn valid_id(id: &str) -> bool {
    id.starts_with(['U', 'W'])
        && (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn slack_code(code: Option<&str>) -> &str {
    code.filter(|c| c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .unwrap_or("unknown")
}

async fn exchange(app: &App, code: &str, nonce: &str) -> anyhow::Result<(String, String)> {
    let cfg = &app.config;
    let token = app
        .http
        .post("https://slack.com/api/openid.connect.token")
        .form(&[
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", cfg.client_secret.as_str()),
            (
                "redirect_uri",
                &format!("{}/auth/slack/callback", cfg.public_url),
            ),
            ("grant_type", "authorization_code"),
            ("code", code),
        ])
        .send()
        .await?
        .error_for_status()?
        .json::<TokenResponse>()
        .await?;
    anyhow::ensure!(
        token.ok,
        "Slack refused the code: {}",
        slack_code(token.error.as_deref())
    );
    let keys = app
        .http
        .get("https://slack.com/openid/connect/keys")
        .send()
        .await?
        .error_for_status()?
        .json::<JwkSet>()
        .await?;
    let signed = verify_token(&token, &keys, &cfg.client_id, &cfg.team_id, nonce)?;
    let info = app
        .http
        .post("https://slack.com/api/openid.connect.userInfo")
        .bearer_auth(&token.access_token)
        .send()
        .await?
        .error_for_status()?
        .json::<UserInfo>()
        .await?;
    verified_actor(signed, info)
}

/// How current the Slack answer behind a dashboard request must be.
#[derive(Clone, Copy)]
enum Membership {
    /// Ask Slack now. Sign-in, every change, approval, claim, admin choice and
    /// OAuth return page uses this.
    Live,
    /// Accept an eligible answer from the last 30 seconds. Only for handlers
    /// that read and change nothing; see [`require_read`].
    Recent,
}

async fn live_member(app: &App, actor: &str) -> Result<Member, ApiError> {
    slack_member(app, actor, Membership::Live).await
}

async fn slack_member(app: &App, actor: &str, how: Membership) -> Result<Member, ApiError> {
    if !valid_id(actor) {
        return Err(ApiError::bad("Check the Slack member ID."));
    }
    let found = match how {
        Membership::Live => app.slack.member(actor).await,
        Membership::Recent => app.slack.recent_member(actor).await,
    };
    let member = found.map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not verify Slack membership. Retry or check the workspace connection.",
        )
    })?;
    if !member.eligible || member.team_id != app.config.team_id || member.id != actor {
        sqlx::query("DELETE FROM dashboard_session WHERE team_id=$1 AND actor=$2")
            .bind(&app.config.team_id)
            .bind(actor)
            .execute(&app.db)
            .await?;
        return Err(ApiError::forbidden());
    }
    Ok(member)
}

async fn consume_login(app: &App, browser: &str, state: &str) -> Result<String, ApiError> {
    let cfg = &app.config;
    sqlx::query_scalar::<_, String>(
        "DELETE FROM dashboard_login
        WHERE challenge=$1 AND team_id=$2 AND generation=$3 AND expires_at>now() RETURNING nonce",
    )
    .bind(digest(browser, state))
    .bind(&cfg.team_id)
    .bind(cfg.generation)
    .fetch_optional(&app.db)
    .await?
    .ok_or_else(ApiError::forbidden)
}

/// How a sign-in return ended without a session.
#[derive(Debug, PartialEq)]
enum Refused {
    /// No challenge issued here matched this browser. Nothing is recorded.
    Unknown,
    /// A challenge matched and the sign-in still failed.
    Attempt,
}

pub(crate) enum Login {
    Dashboard(String),
    Preview(String),
}

pub(crate) async fn signed_in(
    app: &App,
    nonce: &str,
    actor: &str,
    team_name: &str,
    old: Option<&str>,
) -> Result<Login, ApiError> {
    if nonce.starts_with("preview.") {
        let redirect = app
            .previews
            .ticket(app, nonce, &app.config.team_id, actor)
            .await
            .ok_or_else(|| {
                tracing::warn!(
                    event = "auth.login",
                    outcome = "denied",
                    reason = "preview",
                    cause = "preview_access",
                    "Slack sign-in refused"
                );
                ApiError::forbidden()
            })?;
        return Ok(Login::Preview(redirect));
    }
    live_member(app, actor).await?;
    Ok(Login::Dashboard(
        create_session(app, actor, team_name, old).await?,
    ))
}

async fn accept_login(
    app: &App,
    browser: &str,
    params: Callback,
    old: Option<&str>,
) -> Result<Login, Refused> {
    let state = params.state.ok_or(Refused::Unknown)?;
    let nonce = consume_login(app, browser, &state)
        .await
        .map_err(|_| Refused::Unknown)?;
    let preview = nonce.starts_with("preview.");
    let refused = |cause: &str| {
        tracing::warn!(
            event = "auth.login",
            outcome = "denied",
            reason = if preview { "preview" } else { "dashboard" },
            cause,
            "Slack sign-in refused"
        );
        ApiError::forbidden()
    };
    let session = async {
        let Some(code) = params.code else {
            return Err(refused(slack_code(params.error.as_deref())));
        };
        let (actor, team_name) = exchange(app, &code, &nonce)
            .await
            .map_err(|error| refused(&error.to_string()))?;
        signed_in(app, &nonce, &actor, &team_name, old).await
    };
    session.await.map_err(|_| Refused::Attempt)
}

/// Records a failed sign-in that began in this installation. The number of
/// rows per hour is capped; refusals beyond the cap appear in the log only.
async fn record_denial(app: &App) {
    if !app.sign_in.record_denial() {
        if let Some(suppressed) = crate::telemetry::NOISE.allow("auth.login") {
            tracing::warn!(
                event = "auth.login",
                outcome = "denied",
                reason = "audit_limit",
                suppressed,
                "failed sign-ins beyond the hourly audit limit are not recorded"
            );
        }
        return;
    }
    if let Ok(mut tx) = app.db.begin().await {
        let _ = audit(&mut tx, &app.config.team_id, "unknown", "login_denied").await;
        let _ = tx.commit().await;
    }
}

async fn create_session(
    app: &App,
    actor: &str,
    team: &str,
    old: Option<&str>,
) -> Result<String, sqlx::Error> {
    let cfg = &app.config;
    let raw = random_token();
    let mut tx = app.db.begin().await?;
    if let Some(previous) = old {
        sqlx::query("DELETE FROM dashboard_session WHERE id=$1")
            .bind(digest("session", previous))
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO dashboard_session(id,actor,team_id,generation,team_name)
        VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(digest("session", &raw))
    .bind(actor)
    .bind(&cfg.team_id)
    .bind(cfg.generation)
    .bind(team)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, &cfg.team_id, actor, "login").await?;
    tx.commit().await?;
    Ok(raw)
}

async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(params): Query<Callback>,
) -> Response {
    let result = match cookie(&headers, LOGIN_COOKIE) {
        Some(token) => accept_login(&app, token, params, cookie(&headers, SESSION_COOKIE)).await,
        // Without the browser's login cookie nothing is looked up or recorded.
        None => Err(Refused::Unknown),
    };
    let mut response = match result {
        Ok(Login::Preview(url)) => Redirect::to(&url).into_response(),
        Ok(Login::Dashboard(raw)) => {
            let mut r = Redirect::to("/").into_response();
            set_cookie(&mut r, SESSION_COOKIE, &raw, 3600);
            r
        }
        Err(refused) => {
            if refused == Refused::Attempt {
                record_denial(&app).await;
            }
            Redirect::to("/?auth=denied").into_response()
        }
    };
    set_cookie(&mut response, LOGIN_COOKIE, "", 0);
    response
}

#[derive(sqlx::FromRow)]
pub struct Session {
    /// The server stores only a digest of the opaque cookie.
    pub id: String,
    pub actor: String,
    team_id: String,
    team_name: String,
    generation: i64,
    recent: bool,
    owner: Option<String>,
    admin: bool,
}

impl Session {
    fn owns(&self) -> bool {
        self.owner.as_deref() == Some(self.actor.as_str())
    }
    fn role(&self, member: &Member) -> &'static str {
        if self.owns() {
            "owner"
        } else if self.admin {
            "admin"
        } else if self.owner.is_none() && member.admin {
            "claim"
        } else {
            "denied"
        }
    }
}

fn request_token<'a>(app: &App, headers: &'a HeaderMap, write: bool) -> Result<&'a str, ApiError> {
    let raw = cookie(headers, SESSION_COOKIE).ok_or_else(ApiError::forbidden)?;
    if write {
        let token = headers
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(ApiError::forbidden)?;
        if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
            != Some(app.config.public_url.as_str())
            || digest("compare", token) != digest("compare", &digest("csrf", raw))
        {
            return Err(ApiError::forbidden());
        }
    }
    Ok(raw)
}

async fn session(app: &App, raw: &str) -> Result<Option<Session>, ApiError> {
    Ok(sqlx::query_as(
        "SELECT s.id,s.actor,s.team_id,s.generation,s.team_name,
           s.signed_in_at > now()-interval '5 minutes' AS recent,
           o.actor AS owner, a.actor IS NOT NULL AS admin
         FROM dashboard_session s JOIN workspace w USING(team_id,generation)
         LEFT JOIN dashboard_owner o ON o.team_id=s.team_id
         LEFT JOIN dashboard_admin a ON a.team_id=s.team_id AND a.actor=s.actor
         WHERE s.id=$1 AND s.team_id=$2 AND s.generation=$3 AND s.expires_at>now()",
    )
    .bind(digest("session", raw))
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&app.db)
    .await?)
}

/// Routes that answer without a dashboard session. Each one either serves
/// build-time content, starts or finishes a sign-in, or authenticates the
/// caller another way (a Slack or Paws signature). Everything else registered
/// on the router is refused by [`gate`] before its handler or extractors run.
const PUBLIC: &[&str] = &[
    "/",
    "/assets/{name}",
    "/docs",
    "/docs/{name}",
    "/auth/slack",
    "/api/session",
    "/api/logout",
    "/slack/events",
    "/slack/interactions",
    "/api/integrations/paws/v1/webhooks/{id}",
    "/webhooks/github",
];

/// The browser return pages of Slack sign-in and of connection OAuth. They are
/// reachable without a session because the browser arrives from another site:
/// each one checks the session or its own single-use state itself and only
/// redirects or refuses. A return page is listed here by its full route
/// template; a new `/auth/.../callback` route stays behind [`gate`] until it is
/// added. The paired connection's return page is named by its plugin and is
/// matched in [`public_route`].
pub(crate) const CALLBACKS: &[&str] = &[
    "/auth/slack/callback",
    "/auth/me/plugins/{provider}/callback",
    "/auth/plugins/{plugin}/callback",
    "/auth/mcp/{application}/callback",
];

/// Whether a route template is reachable without a session: exactly the routes
/// in [`PUBLIC`] and [`CALLBACKS`], plus the return page of the one paired
/// connection that `settings::routes` registers under that plugin's ID.
pub(crate) fn public_route(route: &str) -> bool {
    PUBLIC.contains(&route) || CALLBACKS.contains(&route) || paired_callback(route)
}

fn paired_callback(route: &str) -> bool {
    let id = crate::providers::connection::id();
    !id.is_empty()
        && route
            .strip_prefix("/auth/")
            .and_then(|rest| rest.strip_suffix("/callback"))
            == Some(id)
}

/// Whether a request would start sign-in work in the database or at Slack
/// before any session exists. Such requests pass the [`SignIn`] limiter first.
/// A sign-in return without the browser's login cookie is refused by its
/// handler without that work, so it does not use up the allowance.
fn starts_sign_in(route: &str, headers: &HeaderMap) -> bool {
    match route {
        "/auth/slack" => true,
        "/auth/slack/callback" => cookie(headers, LOGIN_COOKIE).is_some(),
        _ => false,
    }
}

fn too_many_sign_ins() -> Response {
    if let Some(suppressed) = crate::telemetry::NOISE.allow("auth.throttle") {
        tracing::warn!(
            event = "auth.throttle",
            outcome = "refused",
            suppressed,
            "sign-in requests over the limit were refused"
        );
    }
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, "60")],
        "Too many sign-in attempts. Wait a minute and try again.",
    )
        .into_response()
}

/// Deny by default: a request for any registered route that is not a [`public_route`]
/// needs a live dashboard session, whatever its method or body. Handlers keep
/// their own role, CSRF and Slack membership checks; this only guarantees that
/// a route added without one never answers a caller who is not signed in.
/// Unknown paths fall through to the router's empty 404.
///
/// Sign-in requests are counted per client address first, so a caller without
/// a session cannot start unbounded database work.
pub(crate) async fn gate(State(app): State<App>, request: Request, next: Next) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    let gated = route.is_some_and(|route| !public_route(route));
    if route.is_some_and(|route| starts_sign_in(route, request.headers())) {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|peer| peer.0.ip());
        if !app.sign_in.admit(peer) {
            return too_many_sign_ins();
        }
    }
    if gated {
        // Owned before the await: a borrowed request would make this future !Send.
        let raw = cookie(request.headers(), SESSION_COOKIE).map(str::to_owned);
        let known = match raw {
            Some(raw) => session(&app, &raw).await,
            None => Ok(None),
        };
        match known {
            Ok(Some(_)) => {}
            Ok(None) => return ApiError::forbidden().into_response(),
            Err(error) => return error.into_response(),
        }
    }
    next.run(request).await
}

pub(crate) async fn member_actor(
    app: &App,
    headers: &HeaderMap,
    write: bool,
) -> Result<String, ApiError> {
    Ok(member_session(app, headers, write).await?.actor)
}

pub(crate) async fn member_session(
    app: &App,
    headers: &HeaderMap,
    write: bool,
) -> Result<Session, ApiError> {
    let raw = request_token(app, headers, write)?;
    let session = session(app, raw).await?.ok_or_else(ApiError::forbidden)?;
    live_member(app, &session.actor).await?;
    Ok(session)
}

async fn dashboard_session(
    app: &App,
    headers: &HeaderMap,
    write: bool,
) -> Result<Session, ApiError> {
    let raw = request_token(app, headers, write)?;
    let session = session(app, raw).await?.ok_or_else(ApiError::forbidden)?;
    if !session.admin && !session.owns() {
        return Err(ApiError::forbidden());
    }
    Ok(session)
}

/// Emergency stop only. Keep this available during a Slack outage and
/// recheck the session and role under the workspace lock before committing.
pub(crate) async fn require_pause(app: &App, headers: &HeaderMap) -> Result<Session, ApiError> {
    dashboard_session(app, headers, true).await
}

pub async fn require(app: &App, headers: &HeaderMap, write: bool) -> Result<Session, ApiError> {
    let session = dashboard_session(app, headers, write).await?;
    live_member(app, &session.actor).await?;
    Ok(session)
}

/// [`require`] for a handler that only reads. The session, its role and its
/// expiry are checked in the database as always; the Slack membership behind
/// it may be an eligible answer from the last 30 seconds, so that loading one
/// dashboard page does not ask Slack about the same person for every request.
/// Never use this where the handler changes, approves or connects anything.
pub(crate) async fn require_read(app: &App, headers: &HeaderMap) -> Result<Session, ApiError> {
    let session = dashboard_session(app, headers, false).await?;
    slack_member(app, &session.actor, Membership::Recent).await?;
    Ok(session)
}

// All role mutations lock the same workspace row. A request that completed
// its provider checks while another user revoked access must check again.
async fn lock_session(
    tx: &mut Transaction<'_, Postgres>,
    session: &Session,
) -> Result<(), ApiError> {
    sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR UPDATE")
        .bind(&session.team_id)
        .bind(session.generation)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(ApiError::forbidden)?;
    sqlx::query(
        "SELECT 1 FROM dashboard_session
        WHERE id=$1 AND team_id=$2 AND actor=$3 AND generation=$4 AND expires_at>clock_timestamp()
        FOR UPDATE",
    )
    .bind(&session.id)
    .bind(&session.team_id)
    .bind(&session.actor)
    .bind(session.generation)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(ApiError::forbidden)?;
    Ok(())
}

pub async fn check_write(
    tx: &mut Transaction<'_, Postgres>,
    session: &Session,
) -> Result<(), ApiError> {
    lock_session(tx, session).await?;
    let owner =
        sqlx::query_scalar::<_, String>("SELECT actor FROM dashboard_owner WHERE team_id=$1")
            .bind(&session.team_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(ApiError::forbidden)?;
    if owner != session.actor {
        if session.owns() {
            return Err(ApiError::forbidden());
        }
        sqlx::query("SELECT 1 FROM dashboard_admin WHERE team_id=$1 AND actor=$2")
            .bind(&session.team_id)
            .bind(&session.actor)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(ApiError::forbidden)?;
    }
    Ok(())
}

async fn current(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let anonymous = Json(json!({"role":"anonymous","team_id":app.config.team_id}));
    let Some(raw) = cookie(&headers, SESSION_COOKIE) else {
        return Ok(anonymous);
    };
    let Some(s) = session(&app, raw).await? else {
        return Ok(anonymous);
    };
    let member = slack_member(&app, &s.actor, Membership::Recent).await?;
    let admins = if s.owns() {
        sqlx::query_scalar::<_, Value>(
            "SELECT to_jsonb(member) FROM (
                 SELECT actor,name,'owner' AS role FROM dashboard_owner WHERE team_id=$1
                 UNION ALL SELECT actor,name,'admin' FROM dashboard_admin WHERE team_id=$1
             ) AS member ORDER BY role DESC, name, actor",
        )
        .bind(&s.team_id)
        .fetch_all(&app.db)
        .await?
    } else {
        Vec::new()
    };
    Ok(Json(json!({
        "role":s.role(&member),"name":member.name,"actor":s.actor,"admins":admins,
        "team":s.team_name,"team_id":s.team_id,"csrf":digest("csrf",raw),
        "slack_role":if member.admin {"Workspace owner or admin"}else{"Workspace member"},
    })))
}

async fn claim(State(app): State<App>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let raw = request_token(&app, &headers, true)?;
    let s = session(&app, raw).await?.ok_or_else(ApiError::forbidden)?;
    let member = live_member(&app, &s.actor).await?;
    let mut tx = app.db.begin().await?;
    lock_session(&mut tx, &s).await?;
    if !member.admin {
        audit(&mut tx, &s.team_id, &s.actor, "claim_denied").await?;
        tx.commit().await?;
        return Err(ApiError::forbidden());
    }
    let result = sqlx::query(
        "INSERT INTO dashboard_owner(team_id,actor,name)
        VALUES($1,$2,$3) ON CONFLICT(team_id) DO NOTHING",
    )
    .bind(&s.team_id)
    .bind(&s.actor)
    .bind(member.name)
    .execute(&mut *tx)
    .await?;
    let won = result.rows_affected() == 1;
    audit(
        &mut tx,
        &s.team_id,
        &s.actor,
        if won { "owner_claimed" } else { "claim_denied" },
    )
    .await?;
    if won {
        sqlx::query("DELETE FROM dashboard_session WHERE team_id=$1 AND actor=$2 AND id<>$3")
            .bind(&s.team_id)
            .bind(&s.actor)
            .bind(&s.id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    if !won {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Hoot already has an owner. Ask the owner for dashboard access.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn preview(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let s = require(&app, &headers, false).await?;
    if !s.owns() {
        return Err(ApiError::forbidden());
    }
    let target = live_member(&app, &id).await?;
    Ok(Json(json!({"actor":target.id,"name":target.name})))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Add,
    Remove,
    Transfer,
}

#[derive(Deserialize)]
struct AdminChange {
    action: Action,
    actor: String,
}

async fn change_admin(
    State(app): State<App>,
    headers: HeaderMap,
    Json(change): Json<AdminChange>,
) -> Result<Response, ApiError> {
    let s = require(&app, &headers, true).await?;
    if !s.owns() {
        return Err(ApiError::forbidden());
    }
    let target = &change.actor;
    if !valid_id(target) || target == &s.actor {
        return Err(ApiError::bad("Choose another Slack member."));
    }
    if matches!(change.action, Action::Transfer) && !s.recent {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Sign in again before transferring ownership.",
        ));
    }
    // The owner must be able to remove a member after they leave Slack.
    let name = if matches!(change.action, Action::Remove) {
        String::new()
    } else {
        live_member(&app, target).await?.name
    };
    let mut tx = app.db.begin().await?;
    check_write(&mut tx, &s).await?;
    let event = match change.action {
        Action::Add => {
            let added = sqlx::query(
                "INSERT INTO dashboard_admin(team_id,actor,name)
                VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
            )
            .bind(&s.team_id)
            .bind(target)
            .bind(name)
            .execute(&mut *tx)
            .await?;
            if added.rows_affected() == 0 {
                return Err(ApiError::bad("This member is already an admin."));
            }
            "admin_added"
        }
        Action::Remove | Action::Transfer => {
            let deleted = sqlx::query("DELETE FROM dashboard_admin WHERE team_id=$1 AND actor=$2")
                .bind(&s.team_id)
                .bind(target)
                .execute(&mut *tx)
                .await?;
            if deleted.rows_affected() == 0 {
                return Err(ApiError::bad("Choose a current Hoot admin."));
            }
            if matches!(change.action, Action::Transfer) {
                sqlx::query(
                    "INSERT INTO dashboard_admin(team_id, actor, name)
                    SELECT team_id,actor,name FROM dashboard_owner WHERE team_id=$1",
                )
                .bind(&s.team_id)
                .execute(&mut *tx)
                .await?;
                sqlx::query("UPDATE dashboard_owner SET actor=$1,name=$2 WHERE team_id=$3")
                    .bind(target)
                    .bind(name)
                    .bind(&s.team_id)
                    .execute(&mut *tx)
                    .await?;
                "owner_transferred"
            } else {
                "admin_removed"
            }
        }
    };
    let transfer = matches!(change.action, Action::Transfer);
    sqlx::query(
        "DELETE FROM dashboard_session WHERE team_id=$1 AND (actor=$2 OR ($3 AND actor=$4))",
    )
    .bind(&s.team_id)
    .bind(target)
    .bind(transfer)
    .bind(&s.actor)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, &s.team_id, &s.actor, &format!("{event}:{target}")).await?;
    tx.commit().await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    if transfer {
        set_cookie(&mut response, SESSION_COOKIE, "", 0);
    }
    Ok(response)
}

async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    let raw = request_token(&app, &headers, true)?;
    let mut tx = app.db.begin().await?;
    let actor = sqlx::query_scalar::<_, String>(
        "DELETE FROM dashboard_session WHERE id=$1 AND team_id=$2 RETURNING actor",
    )
    .bind(digest("session", raw))
    .bind(&app.config.team_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(actor) = actor {
        audit(&mut tx, &app.config.team_id, &actor, "logout").await?;
    }
    tx.commit().await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_cookie(&mut response, SESSION_COOKIE, "", 0);
    Ok(response)
}

/// Removes expired sign-in challenges and sessions. Runs with the periodic
/// queue cleanup, so no request has to pay for it.
pub(crate) async fn cleanup(app: &App) -> anyhow::Result<()> {
    for expired in [
        "DELETE FROM dashboard_login WHERE expires_at <= now()",
        "DELETE FROM dashboard_session WHERE expires_at <= now()",
    ] {
        sqlx::query(expired).execute(&app.db).await?;
    }
    Ok(())
}

#[cfg(test)]
pub async fn fixture_session(app: &App, actor: &str) -> anyhow::Result<(String, String)> {
    let token = create_session(app, actor, "Northstar", None).await?;
    Ok((format!("{SESSION_COOKIE}={token}"), digest("csrf", &token)))
}

#[cfg(test)]
pub(crate) async fn test_headers(app: &App, actor: &str) -> HeaderMap {
    let (cookie, csrf) = fixture_session(app, actor).await.unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    headers.insert(header::ORIGIN, app.config.public_url.parse().unwrap());
    headers.insert("x-csrf-token", csrf.parse().unwrap());
    headers
}

#[cfg(test)]
pub async fn admin_headers(app: &App) -> HeaderMap {
    let headers = test_headers(app, "U1").await;
    assert_eq!(
        claim(State(app.clone()), headers.clone()).await.unwrap(),
        StatusCode::NO_CONTENT
    );
    headers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use rsa::{PrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
    use sqlx::PgPool;

    #[test]
    fn signed_oidc_binds_client_workspace_identity_and_nonce() {
        let signing = PrivateKey::new(&mut rand10::rng(), 2048).unwrap();
        let keys=serde_json::from_value::<JwkSet>(json!({"keys":[
            {"kty":"RSA","alg":"RS256","kid":"test","n": URL_SAFE_NO_PAD.encode(signing.n().to_be_bytes_trimmed_vartime()),
             "e": URL_SAFE_NO_PAD.encode(signing.e().to_be_bytes_trimmed_vartime())}
        ]})).unwrap();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test".into());
        let key = EncodingKey::from_rsa_der(signing.to_pkcs1_der().unwrap().as_bytes());
        let issue = |payload: &Value| TokenResponse {
            error: None,
            ok: true,
            access_token: "fake".to_owned(),
            id_token: encode(&header, payload, &key).unwrap(),
        };
        let now = Utc::now().timestamp();
        let claims = json!({"iss":"https://slack.com","sub":"opaque-subject","aud":"client","nonce":"N",
            "iat":now,"exp":now+300,"https://slack.com/team_id":"T1","https://slack.com/user_id":"U1"});
        let verify = |token: &TokenResponse| verify_token(token, &keys, "client", "T1", "N");
        let signed = verify(&issue(&claims)).unwrap();
        let profile = json!({"ok":true,"sub":"opaque-subject","https://slack.com/team_id":"T1",
            "https://slack.com/user_id":"U1","https://slack.com/team_name":"Northstar"});
        let confirmed =
            verified_actor(signed, serde_json::from_value(profile.clone()).unwrap()).unwrap();
        assert_eq!(confirmed, ("U1".to_string(), "Northstar".to_string()));
        for (field, value) in [
            ("sub", json!("U1")),
            ("https://slack.com/user_id", json!("U2")),
            ("https://slack.com/team_id", json!("T2")),
            ("ok", json!(false)),
        ] {
            let mut other = profile.clone();
            other[field] = value;
            let signed = verify(&issue(&claims)).unwrap();
            assert!(
                verified_actor(signed, serde_json::from_value(other).unwrap()).is_err(),
                "{field}"
            );
        }
        for (field, value) in [
            ("iss", json!("https://example.org")),
            ("aud", json!("other")),
            ("nonce", json!("wrong")),
            ("https://slack.com/team_id", json!("T2")),
            ("sub", json!("")),
            ("https://slack.com/user_id", json!("invalid")),
            ("exp", json!(now - 60)),
            ("iat", json!(now + 120)),
            ("at_hash", json!("invalid")),
        ] {
            let mut bad = claims.clone();
            bad[field] = value;
            assert!(verify(&issue(&bad)).is_err(), "{field}");
        }
        let mut forged = issue(&claims);
        forged.id_token.push('A');
        assert!(verify(&forged).is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn login_challenges_are_bound_to_browser_and_single_use(pool: PgPool) {
        let app = fixtures::app(pool).await;
        let r = start(State(app.clone()), Query(SignInParams::default()))
            .await
            .unwrap();
        let location = Url::parse(r.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let query = location
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(location.host_str(), Some("slack.com"));
        assert_eq!(query["scope"], "openid profile");
        let binding = r.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(binding.contains("Secure; HttpOnly; SameSite=Lax"));
        let browser = binding
            .split_once('=')
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap();
        assert!(
            consume_login(&app, &random_token(), &query["state"])
                .await
                .is_err()
        );
        assert!(consume_login(&app, browser, "foreign").await.is_err());
        assert_eq!(
            consume_login(&app, browser, &query["state"]).await.unwrap(),
            query["nonce"]
        );
        assert!(consume_login(&app, browser, &query["state"]).await.is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn claim_once_across_concurrent_logins_and_reinstall(pool: PgPool) {
        let mut app = fixtures::app(pool).await;
        let a = test_headers(&app, "U1").await;
        let b = test_headers(&app, "U3").await;
        let ordinary = test_headers(&app, "U2").await;
        assert!(claim(State(app.clone()), ordinary).await.is_err());
        assert!(require(&app, &a, true).await.is_err());
        let (first, second) = tokio::join!(
            claim(State(app.clone()), a.clone()),
            claim(State(app.clone()), b.clone())
        );
        assert_ne!(first.is_ok(), second.is_ok());
        let (owner, other) = if first.is_ok() { (a, b) } else { (b, a) };
        assert!(require(&app, &owner, true).await.is_ok());
        assert!(require(&app, &other, true).await.is_err());
        assert!(require_pause(&app, &owner).await.is_ok());
        assert!(require_pause(&app, &other).await.is_err());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM dashboard_admin")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(count, 0);
        std::sync::Arc::get_mut(&mut app.config).unwrap().generation += 1;
        crate::initialize(&app).await.unwrap();
        assert!(require(&app, &owner, true).await.is_err());
        assert!(require_pause(&app, &owner).await.is_err());
        let fresh = test_headers(&app, "U1").await;
        assert!(claim(State(app.clone()), fresh).await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM dashboard_owner")
                .fetch_one(&app.db)
                .await
                .unwrap(),
            1
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn disconnected_member_cannot_use_an_old_session(pool: PgPool) {
        let app = fixtures::app(pool).await;
        let owner = admin_headers(&app).await;
        // The stored admin pre-dates removal from Slack.
        sqlx::query(
            "INSERT INTO dashboard_admin(team_id,actor,name) VALUES('T1','U4','Former admin')",
        )
        .execute(&app.db)
        .await
        .unwrap();
        let stale = test_headers(&app, "U4").await;
        assert!(require(&app, &stale, true).await.is_err());
        assert_eq!(
            current(State(app.clone()), stale).await.unwrap().0["role"],
            "anonymous"
        );
        edit(&app, &owner, Action::Remove, "U4").await.unwrap();

        edit(&app, &owner, Action::Add, "U2").await.unwrap();
        sqlx::query("UPDATE dashboard_session SET signed_in_at=now()-interval '6 minutes'")
            .execute(&app.db)
            .await
            .unwrap();
        assert!(edit(&app, &owner, Action::Transfer, "U2").await.is_err());
        sqlx::query("UPDATE dashboard_session SET expires_at=now()-interval '1 minute'")
            .execute(&app.db)
            .await
            .unwrap();
        assert!(require(&app, &owner, true).await.is_err());
        assert!(require_pause(&app, &owner).await.is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn only_read_requests_reuse_a_recent_slack_answer(pool: PgPool) {
        use std::sync::atomic::Ordering;
        let slack = std::sync::Arc::new(fixtures::FakeSlack::default());
        slack.remember_members.store(true, Ordering::Relaxed);
        let mut app = fixtures::app(pool).await;
        app.slack = slack.clone();
        let lookups = || slack.member_lookups.load(Ordering::Relaxed);
        let owner = admin_headers(&app).await;

        // Reads share the answer Slack gave when the owner claimed.
        let asked = lookups();
        for _ in 0..3 {
            require_read(&app, &owner).await.unwrap();
        }
        let shown = current(State(app.clone()), owner.clone()).await.unwrap();
        assert_eq!(shown.0["role"], "owner");
        assert_eq!(lookups(), asked);
        // Everything else asks Slack every time, whatever was just answered.
        require(&app, &owner, true).await.unwrap();
        require(&app, &owner, false).await.unwrap();
        member_session(&app, &owner, false).await.unwrap();
        edit(&app, &owner, Action::Add, "U2").await.unwrap();
        assert!(lookups() >= asked + 4, "{} {asked}", lookups());

        // Slack stops answering. A read still has its recent answer; a change
        // is refused at once, and that refusal ends the reuse for reads too.
        slack.offline.store(true, Ordering::Relaxed);
        require_read(&app, &owner).await.unwrap();
        assert!(require(&app, &owner, true).await.is_err());
        assert!(edit(&app, &owner, Action::Add, "U3").await.is_err());
        assert!(require_read(&app, &owner).await.is_err());
        slack.offline.store(false, Ordering::Relaxed);
        require_read(&app, &owner).await.unwrap();

        // The dashboard role is read from the database on every request, so
        // removing an admin is never delayed by a recent Slack answer.
        let admin = test_headers(&app, "U2").await;
        require_read(&app, &admin).await.unwrap();
        edit(&app, &owner, Action::Remove, "U2").await.unwrap();
        assert!(require_read(&app, &admin).await.is_err());
        // Someone Slack reports as ineligible is never remembered.
        let guest = test_headers(&app, "U4").await;
        assert!(require_read(&app, &guest).await.is_err());
        assert!(slack.members.recent("T1", "U4").is_none());
    }

    async fn count(app: &App, query: &'static str) -> i64 {
        sqlx::query_scalar(query).fetch_one(&app.db).await.unwrap()
    }

    /// One request through the whole router, as a browser at `peer` would send it.
    async fn get(app: &App, peer: Option<[u8; 4]>, uri: &str, cookies: Option<&str>) -> Response {
        use tower::ServiceExt;
        let mut request = axum::http::Request::get(uri);
        if let Some(cookies) = cookies {
            request = request.header(header::COOKIE, cookies);
        }
        let mut request = request.body(axum::body::Body::empty()).unwrap();
        if let Some(peer) = peer {
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((peer, 40000))));
        }
        crate::web::router(app.clone())
            .oneshot(request)
            .await
            .unwrap()
    }

    /// Starts a sign-in and gives back the browser cookie and the state.
    async fn begin(app: &App, peer: Option<[u8; 4]>) -> (String, String) {
        let r = get(app, peer, "/auth/slack", None).await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        let location = Url::parse(r.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let state = location
            .query_pairs()
            .find_map(|(key, value)| (key == "state").then(|| value.into_owned()))
            .unwrap();
        let cookie = r.headers()[header::SET_COOKIE].to_str().unwrap();
        (cookie.split(';').next().unwrap().to_owned(), state)
    }

    fn denied(response: &Response) -> bool {
        response.status() == StatusCode::SEE_OTHER
            && response.headers()[header::LOCATION] == "/?auth=denied"
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn sign_in_return_without_a_started_login_uses_no_database(pool: PgPool) {
        let app = fixtures::app(pool).await;
        const DENIALS: &str = "SELECT count(*) FROM audit_log WHERE action='login_denied'";
        let callback = "/auth/slack/callback?code=code&state=state";
        // With every pooled connection held, a handler that needed the
        // database would wait for one instead of answering.
        let mut held = Vec::new();
        for _ in 0..app.db.options().get_max_connections() {
            held.push(app.db.acquire().await.unwrap());
        }
        let answered = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            get(&app, Some([203, 0, 113, 1]), callback, None),
        )
        .await
        .expect("a return without the login cookie must not wait for the database");
        assert!(denied(&answered));
        assert!(
            answered.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .starts_with("__Host-hoot-login=; ")
        );
        drop(held);
        assert_eq!(count(&app, DENIALS).await, 0);

        // A cookie that matches no challenge issued here is refused unrecorded.
        let unknown = format!("{LOGIN_COOKIE}={}", random_token());
        assert!(denied(&get(&app, None, callback, Some(&unknown)).await));
        assert_eq!(count(&app, DENIALS).await, 0);

        // A sign-in that was started here and then fails is recorded once.
        let (browser, state) = begin(&app, None).await;
        let failed = format!("/auth/slack/callback?state={state}");
        assert!(denied(&get(&app, None, &failed, Some(&browser)).await));
        assert_eq!(count(&app, DENIALS).await, 1);
        assert!(denied(&get(&app, None, &failed, Some(&browser)).await));
        assert_eq!(count(&app, DENIALS).await, 1);

        // Recorded failures stop at the hourly limit. The refusal stays the same.
        for _ in 0..31 {
            let (browser, state) = begin(&app, None).await;
            let failed = format!("/auth/slack/callback?state={state}");
            assert!(denied(&get(&app, None, &failed, Some(&browser)).await));
        }
        assert_eq!(count(&app, DENIALS).await, 30);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn sign_in_requests_over_the_limit_never_reach_the_database(pool: PgPool) {
        let app = fixtures::app(pool).await;
        const LOGINS: &str = "SELECT count(*) FROM dashboard_login";
        let busy = Some([203, 0, 113, 1]);
        let (browser, state) = begin(&app, busy).await;
        for _ in 1..30 {
            begin(&app, busy).await;
        }
        assert_eq!(count(&app, LOGINS).await, 30);

        let refused = get(&app, busy, "/auth/slack", None).await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers()[header::RETRY_AFTER], "60");
        assert!(refused.headers().get(header::SET_COOKIE).is_none());
        let body = axum::body::to_bytes(refused.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            body,
            "Too many sign-in attempts. Wait a minute and try again."
        );
        assert_eq!(count(&app, LOGINS).await, 30);

        // The return leg is held to the same allowance: the challenge stays unused.
        let finish = format!("/auth/slack/callback?state={state}");
        let refused = get(&app, busy, &finish, Some(&browser)).await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(count(&app, LOGINS).await, 30);
        assert_eq!(
            count(
                &app,
                "SELECT count(*) FROM audit_log WHERE action='login_denied'"
            )
            .await,
            0
        );
        // A return without the login cookie costs nothing and is still answered.
        assert!(denied(&get(&app, busy, &finish, None).await));

        // Another address is unaffected, and so is the rest of the dashboard.
        begin(&app, Some([203, 0, 113, 2])).await;
        assert_eq!(count(&app, LOGINS).await, 31);
        let session = get(&app, busy, "/api/session", None).await;
        assert_eq!(session.status(), StatusCode::OK);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn expired_logins_and_sessions_leave_with_the_periodic_cleanup(pool: PgPool) {
        let app = fixtures::app(pool).await;
        const ROWS: &str = "SELECT (SELECT count(*) FROM dashboard_login)*10
            + (SELECT count(*) FROM dashboard_session)";
        let live = test_headers(&app, "U1").await;
        test_headers(&app, "U2").await;
        sqlx::query(
            "UPDATE dashboard_session SET expires_at=now()-interval '1 minute' WHERE actor='U2'",
        )
        .execute(&app.db)
        .await
        .unwrap();
        start(State(app.clone()), Query(SignInParams::default()))
            .await
            .unwrap();
        sqlx::query("UPDATE dashboard_login SET expires_at=now()-interval '1 minute'")
            .execute(&app.db)
            .await
            .unwrap();
        // Starting a sign-in adds its own challenge and removes nothing.
        start(State(app.clone()), Query(SignInParams::default()))
            .await
            .unwrap();
        assert_eq!(count(&app, ROWS).await, 22);
        cleanup(&app).await.unwrap();
        assert_eq!(count(&app, ROWS).await, 11);
        // The live session survives the cleanup.
        assert!(member_session(&app, &live, false).await.is_ok());
    }

    async fn edit(
        app: &App,
        headers: &HeaderMap,
        action: Action,
        id: &str,
    ) -> Result<Response, ApiError> {
        change_admin(
            State(app.clone()),
            headers.clone(),
            Json(AdminChange {
                action,
                actor: id.into(),
            }),
        )
        .await
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn admin_changes_revoke_sessions_and_block_stale_writes(pool: PgPool) {
        let app = fixtures::app(pool).await;
        let owner = admin_headers(&app).await;
        let mut bad_csrf = owner.clone();
        bad_csrf.remove("x-csrf-token");
        assert!(require_pause(&app, &bad_csrf).await.is_err());
        assert!(edit(&app, &bad_csrf, Action::Add, "U2").await.is_err());
        let mut cross_site = owner.clone();
        cross_site.insert(header::ORIGIN, "https://example.org".parse().unwrap());
        assert!(require_pause(&app, &cross_site).await.is_err());
        assert!(edit(&app, &cross_site, Action::Add, "U2").await.is_err());
        let former = test_headers(&app, "U2").await;
        assert!(edit(&app, &owner, Action::Add, "U4").await.is_err());
        edit(&app, &owner, Action::Add, "U2").await.unwrap();
        assert!(require(&app, &former, false).await.is_err());
        let admin = test_headers(&app, "U2").await;
        let s = require(&app, &admin, true).await.unwrap();
        assert!(require_pause(&app, &admin).await.is_ok());
        assert!(edit(&app, &admin, Action::Add, "U3").await.is_err());
        edit(&app, &owner, Action::Remove, "U2").await.unwrap();
        assert!(require_pause(&app, &admin).await.is_err());
        assert!(require(&app, &admin, true).await.is_err());
        let mut tx = app.db.begin().await.unwrap();
        assert!(check_write(&mut tx, &s).await.is_err());
        tx.rollback().await.unwrap();
        assert!(edit(&app, &owner, Action::Transfer, "U2").await.is_err());
        edit(&app, &owner, Action::Add, "U2").await.unwrap();
        let admin = test_headers(&app, "U2").await;
        edit(&app, &owner, Action::Transfer, "U2").await.unwrap();
        assert!(require(&app, &owner, false).await.is_err());
        assert!(require(&app, &admin, false).await.is_err());
        let next = test_headers(&app, "U2").await;
        let new_session = current(State(app.clone()), next.clone()).await.unwrap().0;
        assert_eq!(new_session["role"], "owner");
        assert_eq!(new_session["admins"].as_array().unwrap().len(), 2);
        assert_eq!(
            current(State(app.clone()), test_headers(&app, "U1").await)
                .await
                .unwrap()
                .0["role"],
            "admin"
        );
        logout(State(app.clone()), next.clone()).await.unwrap();
        assert!(require(&app, &next, true).await.is_err());
    }
}
