//! Signed Paws notifications. Event data is never an authority for a Slack
//! recipient; only a local receipt originating in a verified Hoot run is.
use crate::{ApiError, App, Delivery, Grant, Job, broker};
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{env, time::Duration};
use uuid::Uuid;
use zeroize::Zeroizing;

mod handoff_origin;
mod record_linear_origin;
pub(crate) use record_linear_origin::{
    LinearOrigin, LinearOriginBinding, record_linear_origin, require_origin_binding,
};
pub(crate) mod setup;

const SUB: &str = "paws-webhook-subscription";
const ID: &str = "paws-webhook-id";
const WHEN: &str = "paws-webhook-timestamp";
const SIGNATURE: &str = "paws-webhook-signature";
const CHALLENGE: &str = "paws-webhook-challenge";
const LIMIT: usize = 8192;

pub(crate) struct Settings {
    subscription: String,
    workspace: String,
    project: Option<String>,
    origin: String,
    key: Zeroizing<String>,
}

impl Settings {
    fn scope_tag(&self) -> String {
        let mut hash = Sha256::new();
        for part in [
            self.subscription.as_str(),
            self.workspace.as_str(),
            self.project.as_deref().unwrap_or(""),
            self.origin.as_str(),
            self.key.as_str(),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        format!("{:x}", hash.finalize())
    }

    pub(crate) fn load() -> Result<Option<Self>> {
        let Some(subscription) = env::var_os("HOOT_PAWS_WEBHOOK_SUBSCRIPTION") else {
            return Ok(None);
        };
        let subscription = subscription
            .into_string()
            .ok()
            .context("invalid subscription")?;
        let workspace = env::var("HOOT_PAWS_WEBHOOK_WORKSPACE")?;
        let project = env::var("HOOT_PAWS_WEBHOOK_PROJECT")?;
        let origin = env::var("HOOT_PAWS_WEBHOOK_ORIGIN")?;
        let url = url::Url::parse(&origin).map_err(|_| anyhow::anyhow!("invalid Paws origin"))?;
        ensure!(
            opaque(&subscription)
                && opaque(&workspace)
                && opaque(&project)
                && url.scheme() == "https"
                && url.origin().ascii_serialization() == origin,
            "invalid Paws webhook configuration"
        );
        let path =
            env::var_os("HOOT_PAWS_WEBHOOK_KEY_FILE").context("missing Paws webhook key file")?;
        let file = std::fs::File::open(path)
            .map_err(|_| anyhow::anyhow!("could not open Paws webhook key file"))?;
        let mut bytes = Zeroizing::new(Vec::new());
        use std::io::Read;
        file.take(67).read_to_end(&mut bytes)?;
        let key = std::str::from_utf8(&bytes)?.trim_end_matches(['\n', '\r']);
        ensure!(hex(key, 64), "invalid Paws webhook signing key");
        Ok(Some(Self {
            subscription,
            workspace,
            project: Some(project),
            origin,
            key: Zeroizing::new(key.to_owned()),
        }))
    }
}

fn opaque(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn issue_key(s: &str) -> bool {
    let Some((prefix, digits)) = s.split_once('-') else {
        return false;
    };
    (1..=32).contains(&prefix.len())
        && prefix.as_bytes()[0].is_ascii_uppercase()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !digits.starts_with('0')
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && digits.parse::<i32>().is_ok_and(|n| n > 0)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str> {
    let mut all = headers.get_all(name).iter();
    let first = all.next().context("missing webhook header")?.to_str()?;
    ensure!(all.next().is_none(), "duplicate webhook header");
    Ok(first)
}
fn authenticated<'a>(
    s: &Settings,
    headers: &'a HeaderMap,
    body: &[u8],
    now: i64,
) -> Result<&'a str> {
    ensure!(
        body.len() <= LIMIT && header(headers, SUB)? == s.subscription,
        "wrong webhook scope"
    );
    let id = header(headers, ID)?;
    let when = header(headers, WHEN)?;
    let signature = header(headers, SIGNATURE)?
        .strip_prefix("v1=")
        .context("wrong signature version")?;
    ensure!(
        opaque(id)
            && hex(signature, 64)
            && when.len() <= 12
            && when.bytes().all(|c| c.is_ascii_digit())
            && now.abs_diff(when.parse()?) <= 300,
        "invalid webhook envelope"
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(s.key.as_bytes())?;
    mac.update(when.as_bytes());
    mac.update(b".");
    mac.update(id.as_bytes());
    mac.update(b".");
    mac.update(body);
    let mut provided = [0u8; 32];
    for (index, byte) in provided.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&signature[index * 2..index * 2 + 2], 16)?;
    }
    mac.verify_slice(&provided)?;
    Ok(id)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u8,
    id: String,
    #[serde(rename = "type")]
    kind: String,
    occurred_at: Option<chrono::DateTime<chrono::Utc>>,
    workspace_id: Option<String>,
    project_id: Option<String>,
    data: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventData {
    issue_id: Uuid,
    issue_key: String,
    url: String,
    pull_number: Option<u32>,
    head: Option<String>,
    question_id: Option<String>,
    session_id: Option<String>,
}
fn label(raw: &str) -> bool {
    (1..=100).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !matches!(raw, "." | "..")
}

fn validate_scope(s: &Settings, event: &Envelope) -> Result<()> {
    ensure!(
        event.occurred_at.is_some()
            && event.workspace_id.as_deref() == Some(&s.workspace)
            && match &s.project {
                Some(project) => event.project_id.as_ref() == Some(project),
                None => event
                    .project_id
                    .as_ref()
                    .is_none_or(|project| Uuid::parse_str(project).is_ok_and(|id| !id.is_nil())),
            },
        "wrong webhook project"
    );
    Ok(())
}

fn validate(s: &Settings, event: &Envelope) -> Result<EventData> {
    validate_scope(s, event)?;
    let d: EventData =
        serde_json::from_str(event.data.as_deref().context("missing event data")?.get())?;
    ensure!(
        !d.issue_id.is_nil() && issue_key(&d.issue_key),
        "invalid issue identity"
    );
    let ok = match event.kind.as_str() {
        "pull_request.ready" => {
            let parts: Vec<_> = d
                .url
                .strip_prefix("https://github.com/")
                .unwrap_or_default()
                .split('/')
                .collect();
            d.question_id.is_none()
                && d.session_id.is_none()
                && d.head.as_deref().is_some_and(|h| hex(h, 40))
                && d.pull_number.is_some_and(|n| {
                    n != 0
                        && matches!(parts.as_slice(), [owner, repo, "pull", number]
                    if label(owner) && label(repo) && *number == n.to_string())
                })
        }
        "question.opened" | "question.answered" => {
            d.head.is_none()
                && d.pull_number.is_none()
                && d.question_id.as_deref().is_some_and(opaque)
                && d.session_id.as_deref().is_none_or(opaque)
                && d.url
                    .strip_prefix("https://linear.app/")
                    .is_some_and(|path| {
                        // Paws emits the workspace-less /issue/{key} link in v1.
                        path.strip_prefix("issue/") == Some(d.issue_key.as_str())
                            || path
                                .split_once("/issue/")
                                .is_some_and(|(slug, key)| opaque(slug) && key == d.issue_key)
                    })
        }
        _ => false,
    };
    ensure!(ok, "invalid webhook event");
    Ok(d)
}

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/integrations/paws/v1/webhooks",
            post(receive).layer(DefaultBodyLimit::max(LIMIT)),
        )
        .merge(setup::routes())
}

async fn receive(
    State(app): State<App>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let Some(s) = &app.paws_notifications else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    receive_for(&app, s, headers, body, true).await
}

async fn receive_for(
    app: &App,
    s: &Settings,
    headers: HeaderMap,
    body: Bytes,
    enabled: bool,
) -> Result<Response, ApiError> {
    let id = authenticated(s, &headers, &body, chrono::Utc::now().timestamp())
        .map_err(|_| ApiError::forbidden())?;
    let invalid = || ApiError::bad("Invalid Paws webhook");
    let event: Envelope = serde_json::from_slice(&body).map_err(|_| invalid())?;
    if event.version != 1 || event.id != id {
        return Err(invalid());
    }
    if event.kind == "webhook.test" {
        if event.occurred_at.is_some()
            || event.workspace_id.is_some()
            || event.project_id.is_some()
            || event.data.is_some()
        {
            return Err(invalid());
        }
        let challenge = header(&headers, CHALLENGE).map_err(|_| invalid())?;
        if !opaque(challenge) {
            return Err(invalid());
        }
        let value = HeaderValue::from_str(challenge).map_err(|_| invalid())?;
        return Ok((StatusCode::OK, [(CHALLENGE, value)]).into_response());
    }
    if headers.contains_key(CHALLENGE) {
        return Err(invalid());
    }
    if !enabled {
        return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
    }
    validate_scope(s, &event).map_err(|_| invalid())?;
    if !matches!(
        event.kind.as_str(),
        "pull_request.ready" | "question.opened" | "question.answered"
    ) {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    // A workspace subscription can emit projectless operational events, but
    // there can be no verified per-project issue origin to receive them.
    if event.project_id.is_none() {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let d = validate(s, &event).map_err(|_| invalid())?;
    sqlx::query("INSERT INTO paws_notification_events (team_id,generation,subscription,event_id,issue_id,kind,link,scope_tag,question_id,project_id)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING")
        .bind(&app.config.team_id).bind(app.config.generation).bind(&s.subscription).bind(id)
        .bind(d.issue_id).bind(event.kind).bind(d.url).bind(s.scope_tag()).bind(d.question_id).bind(event.project_id)
        .execute(&app.db).await.map_err(|_| ApiError::internal())?;
    Ok(StatusCode::ACCEPTED.into_response())
}

pub(crate) async fn reserve_origin(
    app: &App,
    job: &Job,
    grant: &Grant,
    receipt: Uuid,
    grant_id: Uuid,
) -> Result<bool> {
    let Some(s) = &app.paws_notifications else {
        return Ok(false);
    };
    let install = app
        .tools
        .installed
        .get("paws")
        .context("missing Paws app")?;
    if broker::paws::origin(&install.access)? != s.origin {
        return Ok(false);
    }
    sqlx::query("INSERT INTO paws_notification_origins
        (receipt,team_id,generation,subscription,actor,channel,scope_revision,grant_id,connection_revision,plugin_revision,origin)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING")
        .bind(receipt).bind(&job.team_id).bind(job.generation).bind(&s.subscription)
        .bind(&job.actor).bind(&job.channel).bind(job.scope_revision).bind(grant_id)
        .bind(grant.revision).bind(install.revision).bind(&s.origin)
        .execute(&app.db).await?;
    Ok(true)
}
pub(crate) async fn bind_origin(app: &App, receipt: Uuid, issue: Uuid) -> Result<()> {
    let Some(s) = &app.paws_notifications else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE paws_notification_origins SET issue_id=$1 WHERE receipt=$2 AND team_id=$3
        AND generation=$4 AND subscription=$5 AND (issue_id IS NULL OR issue_id=$1)",
    )
    .bind(issue)
    .bind(receipt)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&s.subscription)
    .execute(&app.db)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Notice {
    event_id: String,
    attempts: i32,
    kind: String,
    link: String,
    actor: String,
    channel: String,
    scope_revision: i64,
    grant_id: Uuid,
    connection_revision: i64,
    plugin_revision: i64,
    origin: String,
}

impl Notice {
    async fn allowed(&self, app: &App) -> Result<bool> {
        let cfg = &app.config;
        let member = app.slack.member(&self.actor).await?;
        if !member.eligible || member.team_id != cfg.team_id || member.id != self.actor {
            return Ok(false);
        }
        let channel = app.slack.channel(&self.channel, Some(&self.actor)).await?;
        if channel.id != self.channel {
            return Ok(false);
        }
        let installed = crate::registry::load(app, None).await?;
        let Some(plugin) = installed.installed.get("paws") else {
            return Ok(false);
        };
        if plugin.revision != self.plugin_revision
            || broker::paws::origin(&plugin.access)? != self.origin
        {
            return Ok(false);
        }
        if !crate::channels::network_allowed(
            app,
            &cfg.team_id,
            cfg.generation,
            &self.channel,
            &self.origin,
        )
        .await?
        {
            return Ok(false);
        }
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM channel_workspace w
            JOIN channel_grants g USING(team_id,generation,channel,scope_revision)
            JOIN plugin_installations i USING(team_id,plugin_id)
            JOIN paws_member_grants p USING(team_id,generation)
            WHERE w.team_id=$1 AND w.generation=$2 AND w.channel=$3 AND w.scope_revision=$4
            AND w.active AND g.approved AND g.plugin_id='paws' AND g.connection_id='shared'
            AND g.operation='write' AND g.connection_revision=$5 AND i.state='enabled'
            AND i.revision=$6 AND p.id=$7 AND p.actor=$8 AND p.origin=$9
            AND p.connection_revision=$5 AND p.plugin_revision=$6 AND p.expires_at>clock_timestamp())")
            .bind(&cfg.team_id).bind(cfg.generation).bind(&self.channel).bind(self.scope_revision)
            .bind(self.connection_revision).bind(self.plugin_revision).bind(self.grant_id)
            .bind(&self.actor).bind(&self.origin).fetch_one(&app.db).await?)
    }
}

pub(crate) async fn drain(app: &App, settings: &Settings) -> Result<()> {
    let cfg = &app.config;
    let mut txn = app.db.begin().await?;
    let row: Option<Notice> = sqlx::query_as(
        "SELECT e.event_id,e.attempts,e.kind,e.link,o.actor,o.channel,
        o.scope_revision,o.grant_id,o.connection_revision,o.plugin_revision,o.origin
        FROM paws_notification_events e
        JOIN paws_notification_origins o USING(team_id,generation,subscription,issue_id)
        WHERE e.team_id=$1 AND e.generation=$2 AND e.subscription=$3 AND e.state='pending'
        AND e.retry_at<=clock_timestamp() AND e.expires_at>clock_timestamp()
        AND o.expires_at>clock_timestamp() AND o.origin=$4
        AND e.scope_tag=$5 AND e.kind <> 'question.answered'
        ORDER BY e.expires_at,e.event_id LIMIT 1 FOR UPDATE OF e SKIP LOCKED",
    )
    .bind(&cfg.team_id)
    .bind(cfg.generation)
    .bind(&settings.subscription)
    .bind(&settings.origin)
    .bind(settings.scope_tag())
    .fetch_optional(&mut *txn)
    .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let state = |stage: &'static str| {
        sqlx::query(
            "UPDATE paws_notification_events SET state=$1
        WHERE team_id=$2 AND generation=$3 AND subscription=$4 AND event_id=$5",
        )
        .bind(stage)
        .bind(&cfg.team_id)
        .bind(cfg.generation)
        .bind(&settings.subscription)
        .bind(&row.event_id)
    };
    sqlx::query(
        "UPDATE paws_notification_events SET state='reserved',attempts=attempts+1
        WHERE team_id=$1 AND generation=$2 AND subscription=$3 AND event_id=$4",
    )
    .bind(&cfg.team_id)
    .bind(cfg.generation)
    .bind(&settings.subscription)
    .bind(&row.event_id)
    .execute(&mut *txn)
    .await?;
    txn.commit().await?;
    // No retry after reservation and an ambiguous Slack send. A crashed
    // worker can lose a notification rather than duplicate a private post.
    let result = async {
        if !row.allowed(app).await?
            || !crate::paws_links::verify_notice_grant(
                app, &row.actor, &row.channel, row.scope_revision, row.grant_id,
            ).await?
        {
            return Ok(Delivery::Rejected);
        }
        let text = if row.kind == "pull_request.ready" {
            format!("Your Paws pull request is ready for review: {}", row.link)
        } else {
            format!("Paws raised a question while working on your issue. Open the issue to see whether it still needs input: {}", row.link)
        };
        Ok::<_, anyhow::Error>(app.slack.paws_notice(&row.actor, &text).await)
    }.await;
    let status = match result {
        Ok(Delivery::Sent(_)) => "sent",
        Ok(Delivery::Rejected) => "discarded",
        Ok(Delivery::Uncertain) => "uncertain",
        // Errors above happen before the message, and Slack explicit Retry
        // means it rejected the send. Unknown sends never come back here.
        Err(_) | Ok(Delivery::Retry) if row.attempts < 2 => {
            sqlx::query(
                "UPDATE paws_notification_events SET state='pending',
                retry_at=clock_timestamp()+interval '10 seconds'*attempts
                WHERE team_id=$1 AND generation=$2 AND subscription=$3 AND event_id=$4",
            )
            .bind(&cfg.team_id)
            .bind(cfg.generation)
            .bind(&settings.subscription)
            .bind(&row.event_id)
            .execute(&app.db)
            .await?;
            return Ok(());
        }
        Err(_) | Ok(Delivery::Retry) => "discarded",
    };
    state(status).execute(&app.db).await?;
    Ok(())
}

pub async fn run(app: App, mut stop: tokio::sync::watch::Receiver<()>) {
    let tick = Duration::from_secs(3);
    let sweep = Duration::from_secs(600);
    let now = tokio::time::Instant::now();
    let mut ticks = tokio::time::interval_at(now + tick, tick);
    let mut cleanup = tokio::time::interval_at(now + sweep, sweep);
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = ticks.tick() => {
                if let Some(settings) = &app.paws_notifications {
                    if drain(&app, settings).await.is_err() {
                        tracing::warn!(event="paws.notice", reason="processing_failed");
                    }
                    if handoff_origin::drain(&app, settings, None).await.is_err() {
                        tracing::warn!(event="paws.notice", reason="handoff_origin_processing_failed");
                    }
                }
                if setup::drain(&app).await.is_err() {
                    tracing::warn!(event="paws.notice", reason="installed_binding_processing_failed");
                }
            }
            _ = cleanup.tick() => {
                let events = sqlx::query("DELETE FROM paws_notification_events WHERE team_id=$1 AND generation=$2 AND retain_until<clock_timestamp()")
                    .bind(&app.config.team_id).bind(app.config.generation).execute(&app.db).await;
                let origins = sqlx::query("DELETE FROM paws_notification_origins WHERE team_id=$1 AND generation=$2 AND expires_at<clock_timestamp()")
                    .bind(&app.config.team_id).bind(app.config.generation).execute(&app.db).await;
                let handoff_origins = handoff_origin::cleanup(&app).await;
                let pending_bindings = setup::cleanup(&app).await;
                if events.is_err() || origins.is_err() || handoff_origins.is_err() || pending_bindings.is_err() {
                    tracing::warn!(event="paws.notice", reason="cleanup_failed");
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) use tests::{ISSUE, issue_event, send_fixture_event, settings as fixture_settings};

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use serde_json::json;
    use tower::ServiceExt;

    #[tokio::test]
    async fn unconfigured_worker_stays_supervised_until_shutdown() {
        let mut app = crate::fixtures::offline_app();
        app.paws_notifications = None;
        let (stop, receiver) = tokio::sync::watch::channel(());
        let mut workers = tokio::task::JoinSet::new();
        workers.spawn(run(app, receiver));

        // This is the completion the serve supervisor watches for; an
        // unconfigured worker must not complete while serving.
        assert!(
            tokio::time::timeout(Duration::from_millis(25), workers.join_next())
                .await
                .is_err()
        );
        drop(stop);
        tokio::time::timeout(Duration::from_secs(1), workers.join_next())
            .await
            .expect("worker drains on shutdown")
            .expect("worker was not removed by the cancelled join")
            .expect("worker did not panic");
    }

    pub(crate) const ISSUE: &str = "ad7167f1-4eb1-4c73-8d1d-b6badc481a42";
    pub(crate) fn settings() -> Settings {
        Settings {
            subscription: "subscription_1".into(),
            workspace: "workspace_1".into(),
            project: Some("project_1".into()),
            origin: "https://paws.example.test".into(),
            key: Zeroizing::new("a".repeat(64)),
        }
    }
    pub(crate) fn signed(s: &Settings, id: &str, body: &[u8], now: i64) -> HeaderMap {
        let mut mac = Hmac::<Sha256>::new_from_slice(s.key.as_bytes()).unwrap();
        mac.update(format!("{now}.{id}.").as_bytes());
        mac.update(body);
        let signature: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut headers = HeaderMap::new();
        for (key, value) in [
            (SUB, s.subscription.clone()),
            (ID, id.to_owned()),
            (WHEN, now.to_string()),
            (SIGNATURE, format!("v1={signature}")),
        ] {
            headers.insert(key, HeaderValue::from_str(&value).unwrap());
        }
        headers
    }
    pub(crate) async fn send_fixture_event(app: &App, event: &serde_json::Value) -> StatusCode {
        let body = serde_json::to_vec(event).unwrap();
        let s = app.paws_notifications.as_ref().unwrap();
        let mut req = Request::post("/api/integrations/paws/v1/webhooks")
            .body(Body::from(body.clone()))
            .unwrap();
        *req.headers_mut() = signed(
            s,
            event["id"].as_str().unwrap(),
            &body,
            chrono::Utc::now().timestamp(),
        );
        crate::web::router(app.clone())
            .oneshot(req)
            .await
            .unwrap()
            .status()
    }
    pub(crate) fn issue_event() -> serde_json::Value {
        json!({"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","version":1,"type":"pull_request.ready",
            "occurred_at":"2026-12-19T01:00:00Z","workspace_id":"workspace_1","project_id":"project_1",
            "data":{"issue_id":ISSUE,"issue_key":"DEMO-2","url":"https://github.com/demo/public-repo/pull/2",
            "head":"6".repeat(40),"pull_number":2}})
    }
    #[test]
    fn signature_pins_exact_bytes_subscription_and_recent_timestamp() {
        let s = settings();
        let raw = b"{\"hello\":true}";
        let mut headers = signed(&s, "test", raw, 1_000);
        assert_eq!(authenticated(&s, &headers, raw, 1_300).unwrap(), "test");
        assert!(authenticated(&s, &headers, raw, 1_301).is_err());
        assert!(authenticated(&s, &headers, br#"{"hello": true}"#, 1_000).is_err());
        headers.append(ID, HeaderValue::from_static("test"));
        assert!(authenticated(&s, &headers, raw, 1_000).is_err());
        headers = signed(&s, "test", raw, 1_000);
        headers.insert(SUB, HeaderValue::from_static("subscription_2"));
        assert!(authenticated(&s, &headers, raw, 1_000).is_err());
    }
    #[test]
    fn validates_pr_and_question_links_and_ignores_no_hidden_identity() {
        let s = settings();
        let original = issue_event();
        assert!(validate(&s, &serde_json::from_value(original.clone()).unwrap()).is_ok());
        for raw in [
            "https://github.com/demo/repo/pull/2?token=x",
            "https://github.com@evil.test/demo/repo/pull/2",
            "https://github.com/demo/repo/pull/3",
            "https://github.com/demo/repo/pull/2>\n<!channel>",
        ] {
            let mut changed = original.clone();
            changed["data"]["url"] = json!(raw);
            assert!(validate(&s, &serde_json::from_value(changed).unwrap()).is_err());
        }
        let mut extra = original.clone();
        extra["data"]["actor"] = json!("U2");
        assert!(validate(&s, &serde_json::from_value(extra).unwrap()).is_err());
        let duplicate = original.to_string().replace(
            r#""issue_key":"DEMO-2""#,
            r#""issue_key":"DEMO-2","issue_key":"DEMO-9""#,
        );
        assert!(validate(&s, &serde_json::from_str(&duplicate).unwrap()).is_err());
        let mut question = original;
        question["type"] = json!("question.opened");
        question["data"] = json!({"issue_id":ISSUE,"issue_key":"DEMO-2",
            "url":"https://linear.app/demo/issue/DEMO-2","question_id":"question_1"});
        assert!(validate(&s, &serde_json::from_value(question.clone()).unwrap()).is_ok());
        for raw in [
            "https://linear.app/issue/DEMO-3",
            "https://linear.app/issue/DEMO-2?private=1",
            "https://linear.app/issue/DEMO-2#comment",
            "https://linear.app/issue/DEMO-2/extra",
            "https://linear.app/demo/issue/DEMO-3",
            "https://linear.app/other/demo/issue/DEMO-2",
            "https://linear.app.example/issue/DEMO-2",
        ] {
            question["data"]["url"] = json!(raw);
            assert!(validate(&s, &serde_json::from_value(question.clone()).unwrap()).is_err());
        }
        question["data"]["url"] = json!("https://linear.app/issue/DEMO-2");
        assert!(validate(&s, &serde_json::from_value(question.clone()).unwrap()).is_ok());
        question["project_id"] = json!("different");
        assert!(validate(&s, &serde_json::from_value(question).unwrap()).is_err());
    }

    #[test]
    fn accepts_signed_question_captured_from_paws_v1() {
        // Captured from the Paws workspaceWebhookDeliverer lifecycle fixture
        // and signed by Paws postWebhook with the fixed synthetic test key.
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/paws-question-opened-v1.json"
        ))
        .unwrap();
        let body = fixture["body"].as_str().unwrap();
        let event: Envelope = serde_json::from_str(body).unwrap();
        let mut s = settings();
        s.workspace = event.workspace_id.clone().unwrap();
        s.project = event.project_id.clone();
        let mut headers = HeaderMap::new();
        for key in [SUB, ID, WHEN, SIGNATURE] {
            headers.insert(
                key,
                HeaderValue::from_str(fixture["headers"][key].as_str().unwrap()).unwrap(),
            );
        }
        assert_eq!(
            authenticated(&s, &headers, body.as_bytes(), 1_000).unwrap(),
            event.id
        );
        validate(&s, &event).unwrap();
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn signed_event_survives_retry_and_cannot_notify_without_local_origin(db: sqlx::PgPool) {
        let mut app = crate::fixtures::app(db).await;
        app.paws_notifications = Some(std::sync::Arc::new(settings()));
        let s = app.paws_notifications.as_ref().unwrap();
        let event = issue_event();
        let now = chrono::Utc::now().timestamp();
        let id = event["id"].as_str().unwrap();
        let body = serde_json::to_vec(&event).unwrap();
        let request = |body: Vec<u8>, headers: HeaderMap| {
            let mut req = Request::post("/api/integrations/paws/v1/webhooks")
                .body(Body::from(body))
                .unwrap();
            *req.headers_mut() = headers;
            req
        };
        let router = crate::web::router(app.clone());
        for _ in 0..2 {
            let headers = signed(s, id, &body, now);
            let out = router
                .clone()
                .oneshot(request(body.clone(), headers))
                .await
                .unwrap();
            assert_eq!(out.status(), StatusCode::ACCEPTED);
        }
        drain(&app, s).await.unwrap();
        let states: Vec<String> = sqlx::query_scalar("SELECT state FROM paws_notification_events")
            .fetch_all(&app.db)
            .await
            .unwrap();
        assert_eq!(states, ["pending"]);
        let test = br#"{"version":1,"id":"test","type":"webhook.test"}"#;
        let mut headers = signed(s, "test", test, now);
        headers.insert(CHALLENGE, HeaderValue::from_static("probe-1234"));
        let out = router
            .oneshot(request(test.to_vec(), headers))
            .await
            .unwrap();
        assert_eq!(out.status(), StatusCode::OK);
        assert_eq!(out.headers()[CHALLENGE], "probe-1234");
    }
}

#[cfg(test)]
pub(crate) async fn paired_origin_fixture_for_linear(app: &App) -> (Uuid, String, Uuid) {
    let s = Settings {
        project: None,
        ..tests::settings()
    };
    let id = setup::paired_origin_fixture(app, &s).await;
    (id, s.workspace, Uuid::from_u128(106))
}
