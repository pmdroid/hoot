//! Native Hoot → Paws account linking. Slack proves only the local browser
//! actor. Paws obtains its own member consent; it never receives Slack IDs.
use crate::{Access, ApiError, App, Grant, Job, auth, broker, channels, registry, visuals};
use anyhow::{Context, Result, ensure};
use axum::{
    Form, Router,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

const ACCOUNT: &str = "/auth/paws/account";
const CONNECT: &str = "/auth/paws/connect";
const NAME: &str = broker::paws::PLUGIN;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(CONNECT, get(connect))
        .route("/auth/paws/callback", get(callback))
        .route(ACCOUNT, get(account))
        .route("/auth/paws/unlink", post(unlink))
}

fn secret() -> Zeroizing<String> {
    Zeroizing::new(URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()))
}

fn digest(raw: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(raw.as_bytes()))
}

fn page(title: &str, text: &str, controls: &str) -> Response {
    // Only fixed copy or typed/host-generated values are interpolated.
    Html(format!(
        "<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>{title} · Hoot</title><link rel=icon href=/assets/owl.png><link rel=stylesheet href=/assets/style.css><div id=hoot><main class='loading content'><img src=/assets/owl.png width=60 height=60 alt=Hoot><h1>{title}</h1><p>{text}</p>{controls}</main></div></html>"
    )).into_response()
}

#[derive(Clone, sqlx::FromRow)]
struct Attempt {
    id: Uuid,
    actor: String,
    channel: String,
    scope_revision: i64,
    connection_revision: i64,
    plugin_revision: i64,
    origin: String,
    key_id: Option<String>,
    sealed_verifier: Option<Vec<u8>>,
}

#[derive(sqlx::FromRow)]
struct GrantRecord {
    id: Uuid,
    actor: String,
    connection_revision: i64,
    plugin_revision: i64,
    origin: String,
    key_id: String,
    sealed_grant: Vec<u8>,
}

pub(crate) struct PersonalGrant {
    pub id: Uuid,
    pub token: Zeroizing<String>,
}

fn purpose(kind: &str, actor: &str, connection: i64, plugin: i64, origin: &str) -> String {
    format!("paws:{kind}:{actor}:{connection}:{plugin}:{origin}")
}

/// Binds a stored member grant to its actor, revisions and origin.
pub(crate) fn grant_purpose(actor: &str, connection: i64, plugin: i64, origin: &str) -> String {
    purpose("grant", actor, connection, plugin, origin)
}

impl Attempt {
    fn purpose(&self) -> String {
        purpose(
            "verifier",
            &self.actor,
            self.connection_revision,
            self.plugin_revision,
            &self.origin,
        )
    }
}

impl GrantRecord {
    fn open(&self, app: &App) -> Result<PersonalGrant> {
        let purpose = purpose(
            "grant",
            &self.actor,
            self.connection_revision,
            self.plugin_revision,
            &self.origin,
        );
        let bytes = Zeroizing::new(visuals::open(
            &app.config,
            &self.key_id,
            self.id,
            &purpose,
            &self.sealed_grant,
        )?);
        let token = std::str::from_utf8(&bytes)?;
        ensure!(broker::paws::token(token), "invalid personal authorization");
        Ok(PersonalGrant {
            id: self.id,
            token: Zeroizing::new(token.to_owned()),
        })
    }
}

async fn stored(app: &App, actor: &str) -> Result<Option<GrantRecord>> {
    Ok(sqlx::query_as(
        "SELECT id,actor,connection_revision,plugin_revision,origin,key_id,sealed_grant
         FROM paws_member_grants WHERE team_id=$1 AND generation=$2 AND actor=$3 AND expires_at>clock_timestamp()",
    ).bind(&app.config.team_id).bind(app.config.generation).bind(actor).fetch_optional(&app.db).await?)
}

pub(crate) async fn for_job(app: &App, job: &Job, grant: &Grant) -> Result<Option<PersonalGrant>> {
    ensure!(
        app.config.team_id == job.team_id
            && app.config.generation == job.generation
            && grant.approved
            && grant.plugin == NAME
            && grant.operation == Access::Write
            && grant.connection == broker::SHARED,
        "invalid Paws requester context"
    );
    let installed = app
        .tools
        .installed
        .get(NAME)
        .context("missing installed Paws app")?;
    let origin = broker::paws::origin(&installed.access)?;
    stored(app, &job.actor)
        .await?
        .filter(|s| {
            s.connection_revision == grant.revision
                && s.plugin_revision == installed.revision
                && s.origin == origin
        })
        .map(|s| s.open(app))
        .transpose()
}

pub(crate) async fn prompt(app: &App, job: &Job, grant: &Grant) -> Result<()> {
    ensure!(
        crate::slack::valid_id(&job.actor, "UW")
            && app.config.team_id == job.team_id
            && app.config.generation == job.generation
            && grant.approved
            && grant.connection == broker::SHARED,
        "unverified requester"
    );
    let installed = app
        .tools
        .installed
        .get(NAME)
        .context("missing installed Paws app")?;
    let origin = broker::paws::origin(&installed.access)?;
    // Validate the reviewed transport before advertising a link an old plugin
    // archive cannot complete.
    broker::paws::check_link(&installed.access, broker::paws::Link::Start)?;
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "DELETE FROM paws_link_attempts WHERE team_id=$1 AND (expires_at<=now() OR generation<>$2)",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .execute(&mut *tx)
    .await?;
    let ticket = Uuid::new_v4();
    sqlx::query("INSERT INTO paws_link_attempts(id,team_id,generation,actor,channel,scope_revision,connection_revision,plugin_revision,origin)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(ticket).bind(&job.team_id).bind(job.generation).bind(&job.actor).bind(&job.channel)
        .bind(job.scope_revision).bind(grant.revision).bind(installed.revision).bind(origin).execute(&mut *tx).await?;
    tx.commit().await?;
    let url = format!("{}{CONNECT}?ticket={ticket}", app.config.public_url);
    app.slack.ephemeral(&job.channel, &job.actor, Some(&job.root), &format!(
        "<{url}|Connect your Paws account>. After linking, ask me to start the work again. No issue was created."
    )).await
}

pub(crate) async fn forget(app: &App, actor: &str, id: Uuid) -> Result<()> {
    sqlx::query(
        "DELETE FROM paws_member_grants WHERE id=$1 AND team_id=$2 AND generation=$3 AND actor=$4",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(actor)
    .execute(&app.db)
    .await?;
    Ok(())
}

pub(crate) async fn still_current(app: &App, actor: &str, id: Uuid) -> Result<()> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM paws_member_grants
         WHERE id=$1 AND team_id=$2 AND generation=$3 AND actor=$4 AND expires_at>clock_timestamp())",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(actor)
    .fetch_one(&app.db)
    .await?;
    ensure!(current, "Paws personal authorization changed");
    Ok(())
}

/// Browser continuations recheck the same active grant and network policy.
/// A saved browser ticket cannot re-enable a changed or disabled connection.
#[derive(Clone)]
struct LinkGuard {
    app: App,
    attempt: Attempt,
}

#[async_trait::async_trait]
impl broker::Guard for LinkGuard {
    async fn check(&self) -> Result<()> {
        let a = &self.attempt;
        let cfg = &self.app.config;
        let live: bool = sqlx::query_scalar("SELECT EXISTS(
            SELECT FROM channel_workspace w JOIN channel_grants g USING(team_id,generation,channel,scope_revision)
            JOIN plugin_installations i USING(team_id,plugin_id)
            WHERE w.team_id=$1 AND w.generation=$2 AND w.channel=$3 AND w.scope_revision=$4
            AND w.active AND g.approved AND g.plugin_id='paws' AND g.connection_id='shared'
            AND g.operation='write' AND g.connection_revision=$5 AND i.state='enabled' AND i.revision=$6)")
            .bind(&cfg.team_id).bind(cfg.generation).bind(&a.channel).bind(a.scope_revision)
            .bind(a.connection_revision).bind(a.plugin_revision).fetch_one(&self.app.db).await?;
        ensure!(live, "Paws channel authorization changed");
        Ok(())
    }
    async fn check_target(&self, url: &url::Url) -> Result<()> {
        ensure!(
            url.origin().ascii_serialization() == self.attempt.origin
                && channels::network_allowed(
                    &self.app,
                    &self.app.config.team_id,
                    self.app.config.generation,
                    &self.attempt.channel,
                    &self.attempt.origin
                )
                .await?,
            "Paws destination restricted"
        );
        Ok(())
    }
}

async fn transport(app: &App, a: &Attempt) -> Result<broker::Broker> {
    let view = registry::load(app, None).await?;
    let plugin = view.installed.get(NAME).context("Paws is not installed")?;
    ensure!(
        plugin.revision == a.plugin_revision && broker::paws::origin(&plugin.access)? == a.origin,
        "Paws app changed"
    );
    let b = plugin.broker(app, NAME, None).guarded(LinkGuard {
        app: app.clone(),
        attempt: a.clone(),
    });
    #[cfg(test)]
    let b = match &app.setup.endpoint {
        Some(endpoint) => b.with_rewrite(endpoint),
        None => b,
    };
    Ok(b)
}

/// Verify that the same human grant bound to a notification's original
/// request remains authorized at Paws. This read runs only in the host.
pub(crate) async fn verify_notice_grant(
    app: &App,
    actor: &str,
    channel: &str,
    scope_revision: i64,
    grant_id: Uuid,
) -> Result<bool> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Current {
        valid: bool,
    }
    let Some(stored) = stored(app, actor).await?.filter(|r| r.id == grant_id) else {
        return Ok(false);
    };
    let person = stored.open(app)?;
    let attempt = Attempt {
        id: Uuid::nil(),
        actor: actor.to_owned(),
        channel: channel.to_owned(),
        scope_revision,
        connection_revision: stored.connection_revision,
        plugin_revision: stored.plugin_revision,
        origin: stored.origin,
        key_id: None,
        sealed_verifier: None,
    };
    let response: Result<Current> = transport(app, &attempt)
        .await?
        .paws_link(
            broker::paws::Link::Current,
            attempt.connection_revision,
            None,
            Some(&person.token),
        )
        .await;
    match response {
        Ok(response) => {
            still_current(app, actor, grant_id).await?;
            Ok(response.valid)
        }
        Err(err) if err.is::<broker::paws::UserGrantRejected>() => Ok(false),
        Err(err) => Err(err),
    }
}

#[derive(Deserialize)]
struct Invite {
    ticket: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteReply {
    authorization_url: String,
}

fn authorization_url(origin: &str, raw: &str) -> Result<url::Url> {
    let url =
        url::Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid Paws consent destination"))?;
    ensure!(
        url.origin().ascii_serialization() == origin
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url
                .path()
                .strip_prefix("/api/integrations/hoot/v1/links/authorize/")
                .is_some_and(broker::paws::token),
        "unapproved Paws consent destination"
    );
    Ok(url)
}

async fn connect(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Invite>,
) -> Result<Response, ApiError> {
    let session = match auth::member_session(&app, &headers, false).await {
        Ok(session) => session,
        Err(e) if e.status() == StatusCode::FORBIDDEN => {
            return Ok(
                Redirect::to(&format!("/auth/slack?paws_ticket={}", q.ticket)).into_response(),
            );
        }
        Err(e) => return Err(e),
    };
    let a: Attempt = sqlx::query_as(
        "SELECT id,actor,channel,scope_revision,connection_revision,plugin_revision,origin,key_id,sealed_verifier
         FROM paws_link_attempts WHERE id=$1 AND team_id=$2 AND generation=$3 AND actor=$4
         AND expires_at>clock_timestamp() AND browser_session IS NULL",
    ).bind(q.ticket).bind(&app.config.team_id).bind(app.config.generation).bind(&session.actor)
        .fetch_optional(&app.db).await?.ok_or_else(ApiError::forbidden)?;
    let broker = transport(&app, &a).await?;
    let state = secret();
    let verifier = secret();
    let sealed = visuals::seal(&app.config, a.id, &a.purpose(), verifier.as_bytes())?;
    let rows = sqlx::query("UPDATE paws_link_attempts SET browser_session=$2,state_digest=$3,key_id=$4,sealed_verifier=$5
        WHERE id=$1 AND browser_session IS NULL AND expires_at>clock_timestamp()")
        .bind(a.id).bind(&session.id).bind(digest(&state)).bind(&app.config.key_id).bind(sealed)
        .execute(&app.db).await?;
    if rows.rows_affected() != 1 {
        return Err(ApiError::forbidden());
    }
    let started: InviteReply = broker
        .paws_link(
            broker::paws::Link::Start,
            a.connection_revision,
            Some(&json!({"state": state.as_str(), "code_challenge": digest(&verifier)})),
            None,
        )
        .await?;
    let next = authorization_url(&a.origin, &started.authorization_url)?;
    Ok(Redirect::to(next.as_str()).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Callback {
    state: String,
    code: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeReply {
    user_grant: String,
    expires_at: i64,
}

impl Drop for ExchangeReply {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.user_grant.zeroize();
    }
}

async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Result<Response, ApiError> {
    let session = auth::member_session(&app, &headers, false).await?;
    if !broker::paws::token(&q.state)
        || !matches!(
            (&q.code, q.error.as_deref()),
            (Some(_), None) | (None, Some("access_denied"))
        )
        || q.code
            .as_deref()
            .is_some_and(|code| !broker::paws::token(code))
    {
        return Err(ApiError::forbidden());
    }
    let a: Attempt = sqlx::query_as("UPDATE paws_link_attempts SET claimed=true
        WHERE team_id=$1 AND generation=$2 AND actor=$3 AND browser_session=$4 AND state_digest=$5 AND NOT claimed
        AND expires_at>clock_timestamp() RETURNING id,actor,channel,scope_revision,connection_revision,plugin_revision,origin,key_id,sealed_verifier")
        .bind(&app.config.team_id).bind(app.config.generation).bind(&session.actor).bind(&session.id)
        .bind(digest(&q.state)).fetch_optional(&app.db).await?.ok_or_else(ApiError::forbidden)?;
    let Some(code) = q.code else {
        sqlx::query("DELETE FROM paws_link_attempts WHERE id=$1")
            .bind(a.id)
            .execute(&app.db)
            .await?;
        return Ok(page(
            "Paws was not linked",
            "No issue was created. Return to Slack if you want to try again.",
            "",
        ));
    };
    let verifier = Zeroizing::new(visuals::open(
        &app.config,
        a.key_id.as_deref().ok_or_else(ApiError::forbidden)?,
        a.id,
        &a.purpose(),
        a.sealed_verifier
            .as_deref()
            .ok_or_else(ApiError::forbidden)?,
    )?);
    let verifier = std::str::from_utf8(&verifier).map_err(|_| ApiError::forbidden())?;
    let broker = transport(&app, &a).await?;
    let reply: ExchangeReply = broker
        .paws_link(
            broker::paws::Link::Exchange,
            a.connection_revision,
            Some(&json!({"code":code,"code_verifier":verifier})),
            None,
        )
        .await?;
    let expires = DateTime::<Utc>::from_timestamp_millis(reply.expires_at)
        .filter(|ts| *ts > Utc::now())
        .ok_or_else(ApiError::forbidden)?;
    if !broker::paws::token(&reply.user_grant) {
        return Err(ApiError::forbidden());
    }
    let id = Uuid::new_v4();
    let aad = purpose(
        "grant",
        &a.actor,
        a.connection_revision,
        a.plugin_revision,
        &a.origin,
    );
    let sealed = visuals::seal(&app.config, id, &aad, reply.user_grant.as_bytes())?;
    let mut tx = app.db.begin().await?;
    let rows = sqlx::query(
        "DELETE FROM paws_link_attempts WHERE id=$1 AND claimed AND expires_at>clock_timestamp()",
    )
    .bind(a.id)
    .execute(&mut *tx)
    .await?;
    if rows.rows_affected() != 1 {
        return Err(ApiError::forbidden());
    }
    sqlx::query("INSERT INTO paws_member_grants(id,team_id,generation,actor,connection_revision,plugin_revision,origin,key_id,sealed_grant,expires_at)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
        ON CONFLICT(team_id,generation,actor) DO UPDATE SET id=excluded.id,connection_revision=excluded.connection_revision,
        plugin_revision=excluded.plugin_revision,origin=excluded.origin,key_id=excluded.key_id,sealed_grant=excluded.sealed_grant,expires_at=excluded.expires_at")
        .bind(id).bind(&app.config.team_id).bind(app.config.generation).bind(&a.actor)
        .bind(a.connection_revision).bind(a.plugin_revision).bind(&a.origin).bind(&app.config.key_id)
        .bind(sealed).bind(expires).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(page(
        "Paws account connected",
        "Return to Slack and ask Hoot to start the work again. No issue was created during sign-in.",
        "<p><a href='/auth/paws/account'>Manage this connection</a></p>",
    ))
}

async fn account(State(app): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    let session = auth::member_session(&app, &headers, false).await?;
    if stored(&app, &session.actor).await?.is_none() {
        return Ok(page(
            "Paws account",
            "No personal Paws account is linked in Hoot.",
            "",
        ));
    }
    let csrf = auth::member_csrf(&headers)?;
    Ok(page(
        "Paws account",
        "Only your confirmed requests use this personal connection.",
        &format!(
            "<form method=post action=/auth/paws/unlink><input type=hidden name=csrf value='{csrf}'><button class='button danger'>Disconnect my account</button></form>"
        ),
    ))
}

#[derive(Deserialize)]
struct Unlink {
    csrf: String,
}

async fn unlink(
    State(app): State<App>,
    mut headers: HeaderMap,
    Form(q): Form<Unlink>,
) -> Result<Response, ApiError> {
    headers.insert(
        "x-csrf-token",
        HeaderValue::from_str(&q.csrf).map_err(|_| ApiError::forbidden())?,
    );
    let session = auth::member_session(&app, &headers, true).await?;
    let mut tx = app.db.begin().await?;
    sqlx::query("DELETE FROM paws_link_attempts WHERE team_id=$1 AND generation=$2 AND actor=$3")
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&session.actor)
        .execute(&mut *tx)
        .await?;
    let revoked: Option<GrantRecord> = sqlx::query_as(
        "DELETE FROM paws_member_grants WHERE team_id=$1 AND generation=$2 AND actor=$3
         RETURNING id,actor,connection_revision,plugin_revision,origin,key_id,sealed_grant",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&session.actor)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let confirmed = if let Some(record) = revoked {
        revoke(&app, record).await.is_ok()
    } else {
        true
    };
    Ok(page(
        "Paws account disconnected",
        if confirmed {
            "Hoot will no longer use this personal connection."
        } else {
            "Hoot removed the connection. Paws could not confirm revocation; revoke its Hoot grant there as well."
        },
        "",
    ))
}

async fn revoke(app: &App, record: GrantRecord) -> Result<()> {
    let view = registry::load(app, None).await?;
    let plugin = view.installed.get(NAME).context("Paws is not installed")?;
    ensure!(
        plugin.revision == record.plugin_revision
            && broker::paws::origin(&plugin.access)? == record.origin,
        "Paws app changed"
    );
    let allowed: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT FROM workspace_network_rules WHERE team_id=$1 AND generation=$2)
         OR EXISTS(SELECT FROM workspace_network_rules WHERE team_id=$1 AND generation=$2 AND origin=$3)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&record.origin)
    .fetch_one(&app.db)
    .await?;
    ensure!(allowed, "Paws destination restricted");
    let broker = plugin.broker(app, NAME, None);
    #[cfg(test)]
    let broker = match &app.setup.endpoint {
        Some(endpoint) => broker.with_rewrite(endpoint),
        None => broker,
    };
    #[derive(Deserialize)]
    struct Revoked {
        revoked: bool,
    }
    let grant = record.open(app)?;
    let response: Revoked = broker
        .paws_link(
            broker::paws::Link::Revoke,
            record.connection_revision,
            None,
            Some(&grant.token),
        )
        .await?;
    ensure!(response.revoked, "Paws did not confirm revocation");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paws_consent_link_is_exact_origin_and_opaque_path_only() {
        let origin = "https://paws.example.test";
        let route = format!(
            "/api/integrations/hoot/v1/links/authorize/{}",
            "x".repeat(43)
        );
        assert!(authorization_url(origin, &(origin.to_owned() + &route)).is_ok());
        for url in [
            format!("https://other.example.test{route}"),
            format!("{origin}{route}?next=other"),
            format!("{origin}{route}#next"),
            format!("https://user@paws.example.test{route}"),
            format!("{origin}{route}/more"),
            format!("{origin}/oauth/authorize"),
        ] {
            assert!(authorization_url(origin, &url).is_err());
        }
    }
}
