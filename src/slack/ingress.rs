//! Durable admission for authenticated Slack deliveries and the Socket Mode listener.
//! Network lookups and answering happen separately after durable admission.
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use url::Url;
use uuid::Uuid;

use super::{API, read, timestamp, valid_id};
use crate::{App, Event, queue};

pub(super) enum Incoming {
    Human(Event),
    Personal(Event),
    Membership {
        channel: String,
        event_id: String,
        joined: bool,
    },
    Echo {
        channel: String,
        root: String,
        id: Uuid,
        ts: String,
    },
    Stopped {
        channel: String,
        root: String,
        actor: String,
        event_id: String,
        event_ts: String,
    },
}

pub(super) fn parse(payload: &Value, team: &str, app_id: &str, bot: &str) -> Option<Incoming> {
    if payload["type"] != "event_callback"
        || payload["team_id"] != team
        || payload["api_app_id"] != app_id
        || payload["is_ext_shared_channel"] == true
    {
        return None;
    }
    let event = &payload["event"];
    let kind = event["type"].as_str()?;
    if let Some(post) = app_post(payload, team, app_id, bot) {
        return Some(Incoming::Human(post));
    }
    let actor = event["user"].as_str()?;
    let channel = event["channel"].as_str()?;
    if matches!(kind, "member_joined_channel" | "member_left_channel") {
        let event_id = payload["event_id"].as_str()?;
        if actor != bot
            || !valid_id(channel, "C")
            || event["channel_type"] != "C"
            || event.get("team").is_some_and(|t| t != team)
            || event_id.is_empty()
            || event_id.len() > 128
            || !event_id.bytes().all(|c| c.is_ascii_alphanumeric())
        {
            return None;
        }
        return Some(Incoming::Membership {
            channel: channel.into(),
            event_id: event_id.into(),
            joined: kind == "member_joined_channel",
        });
    }
    if kind == "agent_session_stopped" {
        let event_id = payload["event_id"].as_str()?;
        let thread = event["thread_ts"].as_str()?;
        let event_ts = event["event_ts"].as_str()?;
        if actor == bot
            || !valid_id(actor, "UW")
            || !valid_id(channel, "C")
            || !timestamp(thread)
            || !timestamp(event_ts)
            || event_id.is_empty()
            || event_id.len() > 128
            || !event_id.bytes().all(|c| c.is_ascii_alphanumeric())
        {
            return None;
        }
        if let Some(streams) = event.get("streaming_message_ts") {
            let streams = streams.as_array()?;
            if streams.len() > 100 || streams.iter().any(|ts| !ts.as_str().is_some_and(timestamp)) {
                return None;
            }
        }
        return Some(Incoming::Stopped {
            channel: channel.into(),
            root: thread.into(),
            actor: actor.into(),
            event_id: event_id.into(),
            event_ts: event_ts.into(),
        });
    }
    let ts = event["ts"].as_str()?;
    let root = match event.get("thread_ts") {
        Some(thread) => thread.as_str()?,
        None => ts,
    };
    let dm = kind == "message"
        && valid_id(channel, "D")
        && event["channel_type"] == "im"
        && actor != bot
        && event["is_ephemeral"] != true
        && event["response_type"] != "ephemeral";
    if !matches!(kind, "message" | "app_mention")
        || !valid_id(actor, "UW")
        || (!dm && !valid_id(channel, "C"))
        || !timestamp(ts)
        || !timestamp(root)
        || (!dm && super::private_message(event))
        || event["hidden"] == true
        || !event["edited"].is_null()
        || ["team", "source_team", "user_team"]
            .iter()
            .any(|key| event.get(*key).is_some_and(|t| t != team))
    {
        return None;
    }
    // An echo is a receipt, never a new question. Verify the Slack-supplied
    // sender before looking at a block ID, which other apps can also choose.
    if actor == bot {
        if kind != "message"
            || root == ts
            || !valid_id(event["bot_id"].as_str()?, "B")
            || event.get("app_id").is_some_and(|id| id != app_id)
            || event.get("subtype").is_some_and(|s| s != "bot_message")
        {
            return None;
        }
        let tag = event["blocks"][0]["block_id"]
            .as_str()?
            .strip_prefix("hoot:")?;
        return Some(Incoming::Echo {
            channel: channel.into(),
            root: root.into(),
            id: Uuid::parse_str(tag).ok()?,
            ts: ts.into(),
        });
    }
    // message_changed can name the original author and still contain the
    // app mention. Accept only top-level creations, never nested messages.
    if actor == "USLACKBOT"
        || !event["subtype"].is_null()
        || !event["bot_id"].is_null()
        || !event["bot_profile"].is_null()
        || !event["app_id"].is_null()
        || !event["message"].is_null()
    {
        return None;
    }
    let event_id = payload["event_id"].as_str()?;
    let text = event["text"].as_str()?;
    if event_id.is_empty()
        || event_id.len() > 128
        || !event_id.bytes().all(|c| c.is_ascii_alphanumeric())
        || text.contains('\0')
        || text.chars().count() > 40_000
    {
        return None;
    }
    let marker = format!("<@{bot}>");
    let mention = text.contains(&marker);
    let question = text.replace(&marker, " ");
    if question.trim().is_empty() || (kind == "app_mention" && !mention) {
        return None;
    }
    let event = Event {
        event_id: event_id.into(),
        team_id: team.into(),
        actor: actor.into(),
        channel: channel.into(),
        root: root.into(),
        ts: ts.into(),
        text: question.trim().into(),
        mention,
    };
    Some(if dm {
        Incoming::Personal(event)
    } else {
        Incoming::Human(event)
    })
}

/// A channel message another app posted, such as an alert. It never counts as
/// a mention, and nothing Hoot itself posted comes back this way.
fn app_post(payload: &Value, team: &str, app_id: &str, bot: &str) -> Option<Event> {
    let event = &payload["event"];
    let text = |key: &str| event[key].as_str();
    let (channel, ts) = (text("channel")?, text("ts")?);
    let author = text("bot_id").filter(|id| valid_id(id, "B"))?;
    let root = match event.get("thread_ts") {
        Some(thread) => thread.as_str()?,
        None => ts,
    };
    let ours = event["user"] == bot
        || event["app_id"] == app_id
        || event["bot_profile"]["app_id"] == app_id
        || event["blocks"][0]["block_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("hoot:"));
    let event_id = payload["event_id"].as_str()?;
    if ours
        || event["type"] != "message"
        || !(event["subtype"].is_null() || event["subtype"] == "bot_message")
        || event["user"] == "USLACKBOT"
        || !valid_id(channel, "C")
        || !timestamp(ts)
        || !timestamp(root)
        || super::private_message(event)
        || event["hidden"] == true
        || !event["edited"].is_null()
        || !event["message"].is_null()
        || ["team", "source_team", "user_team"]
            .iter()
            .any(|key| event.get(*key).is_some_and(|t| t != team))
        || event_id.is_empty()
        || event_id.len() > 128
        || !event_id.bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    // Alerts often carry their text in blocks or attachments only.
    let text = super::thread::root_text(event);
    (!text.is_empty()).then(|| Event {
        event_id: event_id.into(),
        team_id: team.into(),
        actor: author.into(),
        channel: channel.into(),
        root: root.into(),
        ts: ts.into(),
        text,
        mention: false,
    })
}

// Both transports authenticate the payload before trusting the clicker.
// Recover the thread and destination from our sent receipt, never button text.
async fn button(app: &App, p: &Value) -> Result<()> {
    if p["team"]["id"] != app.config.team_id
        || p["api_app_id"] != app.config.app_id
        || p["user"]
            .get("team_id")
            .is_some_and(|id| id != &app.config.team_id)
        || p["message"]
            .get("app_id")
            .is_some_and(|id| id != &app.config.app_id)
    {
        return Ok(());
    }
    if crate::worker::resume::click(app, p).await? {
        return Ok(());
    }
    if crate::agent::ask::click(app, p).await? {
        return Ok(());
    }
    // An Implementer Stop goes straight to its job, never through the queue.
    if crate::implementer::controls::click(app, p).await?
        != crate::implementer::controls::Click::NotOurs
    {
        return Ok(());
    }
    super::handoff::click(app, p).await?;
    super::handoff::selection(app, p).await?;
    let cfg = &app.config;
    if let Some(click) = crate::visuals::click(p, &cfg.team_id, &cfg.app_id) {
        return crate::visuals::admit(app, click).await;
    }
    let ephemeral = p["container"]["is_ephemeral"] == true;
    if p["container"]["type"] != "message"
        || (!ephemeral
            && (super::private_message(&p["container"]) || super::private_message(&p["message"])))
        || p["message"]
            .get("user")
            .is_some_and(|user| user != &cfg.bot_user_id)
    {
        return Ok(());
    }
    let Some([action]) = p["actions"].as_array().map(Vec::as_slice) else {
        return Ok(());
    };
    let verb = match action["action_id"].as_str() {
        Some("hoot_confirm") => "confirm",
        Some("hoot_cancel") => "cancel",
        _ => return Ok(()),
    };
    let Some(id) = action["value"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
    else {
        return Ok(());
    };
    let (Some(actor), Some(channel), Some(message)) = (
        p["user"]["id"].as_str(),
        p["container"]["channel_id"].as_str(),
        p["container"]["message_ts"].as_str(),
    ) else {
        return Ok(());
    };
    if !valid_id(actor, "UW")
        || !valid_id(channel, "C")
        || !timestamp(message)
        || action["type"] != "button"
        || action["block_id"] != format!("proposal:{id}")
    {
        return Ok(());
    }
    let origin:Option<(String,String)>=sqlx::query_as(
        "SELECT r.channel,r.root FROM queue_runs r JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
         WHERE w.active AND r.id=$1 AND r.team_id=$2 AND r.generation=$3
         AND r.channel=$4 AND coalesce(r.proposal->>'ephemeral','false')=$7
         AND r.reply_ts=$5 AND r.reply_ts<>r.root AND r.actor=$6 AND r.stage='sent' AND r.proposal IS NOT NULL
         AND r.consumed_at IS NULL AND r.proposal_until>clock_timestamp() AND r.expires_at>clock_timestamp()")
        .bind(id).bind(&cfg.team_id).bind(cfg.generation).bind(channel).bind(message).bind(actor).bind(if ephemeral {"true"} else {"false"})
        .fetch_optional(&app.db).await?;
    if origin.is_none() {
        tracing::info!(
            event = "slack.button",
            outcome = "ignored",
            reason = "no_pending_proposal",
            run_id = %id,
            channel,
            "button click does not match a pending proposal"
        );
    }
    if let Some((origin_channel, root)) = origin {
        // The worker checks policy and grants again in this thread.
        if p["message"].get("thread_ts").is_some_and(|ts| ts != &root)
            || p["message"].get("ts").is_some_and(|ts| ts != message)
            || p["container"]
                .get("thread_ts")
                .is_some_and(|ts| ts != &root)
        {
            return Ok(());
        }
        if ephemeral
            && let Some(raw) = p["response_url"]
                .as_str()
                .filter(|s| super::response_hook(s))
        {
            use base64::{Engine, engine::general_purpose::STANDARD};
            let sealed = crate::visuals::seal(cfg, id, "approval_response", raw.as_bytes())?;
            sqlx::query("UPDATE queue_runs SET proposal=jsonb_set(proposal,'{response_hook}',to_jsonb($2::text))
                WHERE id=$1 AND consumed_at IS NULL AND proposal_until>now() AND NOT (proposal ? 'response_hook')")
                .bind(id).bind(STANDARD.encode(sealed)).execute(&app.db).await?;
        }
        // Both buttons share an inbox key. The first accepted click wins even
        // before the worker has consumed the proposal.
        let key = format!("button:{id}");
        queue::admit(
            app,
            &Event {
                team_id: cfg.team_id.clone(),
                channel: origin_channel,
                actor: actor.into(),
                root,
                ts: key.clone(),
                event_id: key,
                text: format!("{verb} {id}"),
                mention: true,
            },
        )
        .await?;
    }
    Ok(())
}

pub(super) const BUDGET: Duration = Duration::from_millis(2500);

pub(super) async fn dispatch(app: &App, payload: &Value) -> Result<Option<String>> {
    let cfg = &app.config;
    if payload["type"] == "block_actions" {
        button(app, payload).await?;
    } else if payload["type"] == "event_callback" {
        match parse(payload, &cfg.team_id, &cfg.app_id, &cfg.bot_user_id) {
            Some(Incoming::Membership {
                channel,
                event_id,
                joined,
            }) => {
                let mut tx = app.db.begin().await?;
                let inserted=sqlx::query("INSERT INTO channel_invitations(team_id,generation,channel,event_id,claimed)
                  SELECT team_id,generation,$3,$4,$5 FROM workspace WHERE team_id=$1 AND generation=$2 ON CONFLICT DO NOTHING")
                    .bind(&cfg.team_id).bind(cfg.generation).bind(&channel).bind(event_id).bind(!joined)
                    .execute(&mut *tx).await?;
                if !joined && inserted.rows_affected() == 1 {
                    crate::settings::deactivate(app, &mut tx, &channel, None)
                        .await
                        .map_err(|_| anyhow!("Could not pause channel"))?;
                    sqlx::query("UPDATE channel_invitations SET claimed=true WHERE team_id=$1 AND generation=$2 AND channel=$3 AND NOT claimed")
                        .bind(&cfg.team_id).bind(cfg.generation).bind(channel).execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
            Some(Incoming::Personal(event)) => {
                // Commit encrypted state before acknowledging the delivery. Never send private text through the channel queue.
                if let Some(reply) = crate::notes::direct_message(app, &event).await? {
                    let slack = app.slack.clone();
                    tokio::spawn(async move {
                        if slack.personal_reply(&event.channel, &reply).await.is_err() {
                            tracing::warn!(event = "memory.dm", outcome = "delivery_failed");
                        }
                    });
                }
            }
            Some(Incoming::Human(event)) => {
                return Ok(queue::admit(app, &event).await?.then_some(event.event_id));
            }
            None if tracing::enabled!(tracing::Level::DEBUG) => {
                let kind = payload["event"]["type"].as_str().unwrap_or("");
                // Only Slack's fixed event type names, never message fields.
                let kind = if kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                    && kind.len() <= 40
                {
                    kind
                } else {
                    "other"
                };
                tracing::debug!(
                    event = "slack.admission",
                    outcome = "ignored",
                    reason = "not_a_question",
                    code = kind,
                    "Slack event skipped"
                );
            }
            Some(Incoming::Echo {
                channel,
                root,
                id,
                ts,
            }) => {
                queue::confirm_echo(app, &cfg.team_id, cfg.generation, &channel, &root, id, &ts)
                    .await?;
            }
            Some(Incoming::Stopped {
                channel,
                root,
                actor,
                event_id,
                event_ts,
            }) => {
                let stopped = queue::native_stop(
                    app,
                    &cfg.team_id,
                    cfg.generation,
                    &channel,
                    &root,
                    &actor,
                    &event_id,
                    &event_ts,
                )
                .await?;
                if stopped {
                    return Ok(Some(event_id));
                }
            }
            None => {}
        }
    }
    Ok(None)
}

pub(crate) async fn commit(app: &App, envelope: &Value) -> Result<(Message, Option<String>)> {
    let envelope_id = envelope["envelope_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| anyhow!("Invalid Slack envelope"))?;
    let payload = &envelope["payload"];
    let event_ref = if (envelope["type"] == "interactive" && payload["type"] == "block_actions")
        || (envelope["type"] == "events_api" && payload["type"] == "event_callback")
    {
        dispatch(app, payload).await?
    } else {
        None
    };
    Ok((
        Message::text(json!({"envelope_id":envelope_id}).to_string()),
        event_ref,
    ))
}

pub(super) fn slack_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| {
        u.scheme() == "wss"
            && u.host_str().is_some_and(|h| h.ends_with(".slack.com"))
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

pub(super) async fn open(
    http: &reqwest::Client,
    token: &str,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
    let data = read(
        http.post(format!("{API}/apps.connections.open"))
            .bearer_auth(token)
            .header("Content-Type", "application/x-www-form-urlencoded"),
    )
    .await?;
    let url = data["url"]
        .as_str()
        .filter(|s| slack_url(s))
        .ok_or_else(|| anyhow!("Invalid Socket Mode URL"))?;
    let limits = WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let (stream, _) = timeout(
        Duration::from_secs(10),
        connect_async_with_config(url, Some(limits), true),
    )
    .await?
    .map_err(|_| anyhow!("Slack connection failed"))?;
    Ok(stream)
}

async fn hello<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut WebSocketStream<S>,
    app_id: &str,
) -> Result<()> {
    timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(raw))) => {
                    let msg: Value =
                        serde_json::from_str(&raw).map_err(|_| anyhow!("Invalid Slack hello"))?;
                    ensure!(
                        msg["type"] == "hello" && msg["connection_info"]["app_id"] == app_id,
                        "Slack socket app mismatch"
                    );
                    return Ok(());
                }
                Some(Ok(Message::Ping(_))) => stream.flush().await?,
                Some(Ok(Message::Pong(_))) => {}
                _ => bail!("Missing Slack hello"),
            }
        }
    })
    .await?
}

// Verify the app handshake. Never enqueue or acknowledge an event on
// this short-lived connection. A real listener opens its own single-use URL.
pub(super) async fn probe<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: WebSocketStream<S>,
    app_id: &str,
) -> Result<()> {
    let result = hello(&mut stream, app_id).await;
    timeout(Duration::from_secs(2), stream.close(None)).await??;
    result
}

async fn connect(app: &App) -> Result<()> {
    app.slack
        .verify()
        .await
        .context("Slack bot verification failed. Check SLACK_BOT_TOKEN and the app installation")?;
    let crate::config::SlackTransport::Socket(token) = &app.config.transport else {
        bail!("Socket Mode disabled");
    };
    let stream = open(&app.http, token)
        .await
        .context("Socket Mode connection failed. Check SLACK_APP_TOKEN and connections:write")?;
    session(app, stream).await
}

pub(super) async fn session<S>(app: &App, mut stream: WebSocketStream<S>) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    hello(&mut stream, &app.config.app_id).await?;
    tracing::info!(
        event = "slack.socket",
        outcome = "connected",
        "Slack Socket Mode connected"
    );
    let mut pinged = false;
    loop {
        let wait = if pinged { 10 } else { 45 };
        let frame = match timeout(Duration::from_secs(wait), stream.next()).await {
            Ok(Some(Ok(msg))) => msg,
            Err(_) if !pinged => {
                timeout(
                    Duration::from_secs(3),
                    stream.send(Message::Ping(Default::default())),
                )
                .await??;
                pinged = true;
                continue;
            }
            _ => bail!("Slack connection interrupted"),
        };
        pinged = false;
        match frame {
            Message::Text(raw) => {
                let started = tokio::time::Instant::now();
                let msg: Value =
                    serde_json::from_str(&raw).map_err(|_| anyhow!("Invalid Slack JSON"))?;
                if msg["type"] == "disconnect" {
                    // Slack refreshes connections routinely. The reason is a fixed enum.
                    let reason = match msg["reason"].as_str() {
                        Some("warning") => "slack_warning",
                        Some("refresh_requested") => "refresh_requested",
                        Some("link_disabled") => "link_disabled",
                        _ => "disconnect",
                    };
                    tracing::info!(
                        event = "slack.socket",
                        outcome = "disconnected",
                        reason,
                        "Slack asked Hoot to reconnect"
                    );
                    return Ok(());
                }
                // On timeout or storage error, drop the connection
                // without acknowledging. Slack may redeliver safely.
                tokio::time::timeout_at(started + BUDGET, async {
                    let (ack, event_ref) = commit(app, &msg).await?;
                    stream.send(ack).await?;
                    tracing::info!(
                        event = "slack.ack",
                        transport = "socket",
                        event_ref,
                        elapsed_ms = crate::telemetry::ms(started.elapsed())
                    );
                    Ok::<_, anyhow::Error>(())
                })
                .await??;
            }
            Message::Ping(_) => {
                // tungstenite queues a Pong automatically.
                timeout(Duration::from_secs(3), stream.flush()).await??;
            }
            Message::Close(_) => {
                tracing::info!(
                    event = "slack.socket",
                    outcome = "disconnected",
                    reason = "closed",
                    "Slack closed the socket"
                );
                return Ok(());
            }
            _ => {}
        }
    }
}

/// Socket Mode URLs are short-lived and single-use. Open a new URL after
/// planned refreshes as well as failures. Never log errors that may contain it.
pub async fn run(app: App) -> Result<()> {
    let mut delay = 1;
    let mut failures = 0u32;
    loop {
        let started = std::time::Instant::now();
        if let Err(e) = connect(&app).await {
            failures += 1;
            if let Some(suppressed) = crate::telemetry::NOISE.allow("slack.socket") {
                let c = crate::telemetry::cause(&e);
                tracing::warn!(
                    event = "slack.socket",
                    outcome = "failed",
                    reason = c.reason,
                    cause = c.detail,
                    code = c.code.as_deref(),
                    attempt = failures,
                    delay_ms = delay * 1000,
                    elapsed_ms = crate::telemetry::ms(started.elapsed()),
                    suppressed,
                    "Slack connection unavailable, reconnecting"
                );
            }
            sleep(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(30);
        } else {
            if failures > 0 {
                tracing::info!(
                    event = "slack.socket",
                    outcome = "recovered",
                    attempt = failures,
                    "Slack connection recovered"
                );
            }
            failures = 0;
            crate::telemetry::NOISE.reset("slack.socket");
            delay = 1;
            sleep(Duration::from_millis(250)).await;
        }
    }
}

// Claim before posting. An ambiguous Slack timeout must not spam the channel.
pub(crate) async fn send_invitation(app: &App) -> Result<()> {
    let cfg = &app.config;
    let channel: Option<String> = sqlx::query_scalar(
        "UPDATE channel_invitations SET claimed=true
        WHERE team_id=$1 AND generation=$2 AND event_id=(
            SELECT event_id FROM channel_invitations WHERE team_id=$1 AND generation=$2
            AND NOT claimed AND created_at>now()-interval '1 hour'
            ORDER BY created_at LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING channel",
    )
    .bind(&cfg.team_id)
    .bind(cfg.generation)
    .fetch_optional(&app.db)
    .await?;
    let Some(channel) = channel else {
        return Ok(());
    };
    let verified = app.slack.channel(&channel, None).await?;
    ensure!(verified.id == channel, "Unexpected channel");
    let eligible:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM workspace w WHERE w.team_id=$1 AND w.generation=$2
        AND NOT EXISTS(SELECT FROM channel_workspace WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active))")
        .bind(&cfg.team_id).bind(cfg.generation).bind(&channel).fetch_one(&app.db).await?;
    if eligible {
        app.slack
            .invite(
                &channel,
                &format!("{}/?setup_channel={channel}", cfg.public_url),
            )
            .await?;
    }
    Ok(())
}

pub async fn invitations(app: App) {
    loop {
        if let Err(e) = send_invitation(&app).await
            && let Some(suppressed) = crate::telemetry::NOISE.allow("slack.invitation")
        {
            let c = crate::telemetry::cause(&e);
            tracing::warn!(
                event = "slack.invitation",
                outcome = "failed",
                reason = c.reason,
                cause = c.detail,
                code = c.code.as_deref(),
                suppressed,
                "Slack channel setup notice skipped or failed"
            );
        }
        sleep(Duration::from_secs(1)).await;
    }
}
