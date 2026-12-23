use super::*;
use crate::{Delivery, visuals};
use anyhow::{Result, ensure};
use serde_json::json;
use sqlx::PgPool;

pub(crate) fn requested(job: &Job) -> bool {
    job.mention
        && job.watch_parent.is_none()
        && link::request(&job.text).is_some_and(|s| !s.is_empty())
}

fn continuing(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower
        .strip_prefix("please ")
        .unwrap_or(&lower)
        .starts_with("continue ")
        || lower.ends_with(" and continue the investigation there")
        || lower.ends_with(" and continue investigating there")
}

pub(crate) async fn click(app: &App, p: &Value) -> Result<()> {
    let Some([a]) = p["actions"].as_array().map(Vec::as_slice) else {
        return Ok(());
    };
    let state = match a["action_id"].as_str() {
        Some("handoff_send") => "approved",
        Some("handoff_cancel") => "cancelled",
        _ => return Ok(()),
    };
    let Some(id) = a["value"].as_str().and_then(|v| Uuid::parse_str(v).ok()) else {
        return Ok(());
    };
    if p["type"] != "block_actions"
        || p["api_app_id"] != app.config.app_id
        || p["team"]["id"] != app.config.team_id
        || p["container"]["type"] != "message"
        || p["container"]["is_ephemeral"] != true
        || a["type"] != "button"
        || a["block_id"] != format!("approval:{id}")
    {
        return Ok(());
    }
    sqlx::query("WITH clicked AS (
        UPDATE handoff_destinations d SET state=$2 FROM queue_runs r
        WHERE d.id=$1 AND d.state='preview' AND d.requester=$3 AND d.expires_at>clock_timestamp()
        AND r.id=d.run_id AND r.actor=d.requester AND r.channel=$4 AND r.team_id=$5 AND r.generation=$6
        AND r.stage='read' AND r.expires_at>clock_timestamp() RETURNING d.run_id)
        UPDATE queue_runs SET ready_at=now(),attempts=0 WHERE id IN (SELECT run_id FROM clicked)")
        .bind(id).bind(state).bind(p["user"]["id"].as_str()).bind(p["container"]["channel_id"].as_str())
        .bind(&app.config.team_id).bind(app.config.generation).execute(&app.db).await?;
    Ok(())
}

pub(crate) async fn echo(
    db: &PgPool,
    team: &str,
    generation: i64,
    channel: &str,
    root: &str,
    id: Uuid,
    ts: &str,
) -> Result<bool> {
    let result=sqlx::query("WITH delivered AS (
        UPDATE handoff_destinations d SET state='sent',reply_ts=$6 FROM queue_runs r
        WHERE d.id=$1 AND d.state='reconcile' AND d.channel=$2 AND d.root=$3
        AND r.id=d.run_id AND r.team_id=$4 AND r.generation=$5 AND r.expires_at>now()
        RETURNING d.run_id)
        UPDATE queue_runs SET ready_at=now(), attempts=0 WHERE id IN (SELECT run_id FROM delivered)")
        .bind(id).bind(channel).bind(root).bind(team).bind(generation).bind(ts).execute(db).await?;
    Ok(result.rows_affected() == 1)
}

fn decode(app: &App, id: Uuid, draft: &[u8]) -> Result<String> {
    Ok(String::from_utf8(visuals::open_unlabelled(
        &app.config,
        id,
        "handoff",
        draft,
    )?)?)
}

pub(crate) async fn continuation(app: &App, job: &Job) -> Result<Option<crate::Turn>> {
    let Some(grants) = &job.grants else {
        return Ok(None);
    };
    let digest = Sha256::digest(serde_json::to_vec(&grants.0)?).to_vec();
    let row:Option<(Uuid,String,Vec<u8>)>=sqlx::query_as("SELECT d.id,d.reply_ts,d.draft FROM handoff_destinations d
        JOIN queue_runs r ON r.id=d.run_id WHERE d.channel=$1 AND d.root=$2 AND d.target_revision=$3
        AND r.team_id=$4 AND r.generation=$5 AND r.expires_at>now() AND d.continuing AND d.reply_ts IS NOT NULL
        AND d.grant_digest=$7 AND d.reply_ts::numeric<$6::numeric ORDER BY d.reply_ts::numeric DESC LIMIT 1")
        .bind(&job.channel).bind(&job.root).bind(job.scope_revision).bind(&job.team_id).bind(job.generation).bind(&job.ts).bind(digest)
        .fetch_optional(&app.db).await?;
    let Some((id, reply_ts, draft)) = row else {
        return Ok(None);
    };
    Ok(Some(crate::Turn {
        actor: String::new(),
        question: String::new(),
        ts: job.root.clone(),
        reply_ts,
        answer: decode(app, id, &draft)?,
        tools: Vec::new(),
        private: None,
    }))
}

fn block(id: Uuid, text: &str) -> Value {
    json!({"type":"section","block_id":format!("hoot:{id}"),"text":{"type":"plain_text","emoji":false,"text":text}})
}

async fn transition(
    app: &App,
    job: &Job,
    id: Uuid,
    from: &str,
    to: &str,
    draft: Option<Vec<u8>>,
) -> Result<()> {
    // Release the lease in the same commit as the state change. Only a
    // click, verified receipt, definite retry or expiry wakes the run.
    let mut tx = app.db.begin().await?;
    let updated=sqlx::query("WITH moved AS (
        UPDATE handoff_destinations d SET state=$4,draft=coalesce($5,draft),continuing=$6 FROM queue_runs r
        WHERE d.id=$1 AND d.state=$3 AND d.run_id=r.id AND r.token=$2 AND r.stage='read'
        AND EXISTS(SELECT FROM channel_workspace w WHERE w.team_id=r.team_id AND w.generation=r.generation AND w.active AND w.channel=r.channel AND w.scope_revision=r.scope_revision)
        AND EXISTS(SELECT FROM channel_workspace w WHERE w.team_id=r.team_id AND w.generation=r.generation AND w.active AND w.channel=d.channel AND w.scope_revision=d.target_revision)
        AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp() AND d.expires_at>clock_timestamp()
        AND NOT EXISTS (SELECT FROM queue_threads t WHERE t.team_id=r.team_id AND t.generation=r.generation AND t.muted
          AND ((t.channel,t.root,t.scope_revision)=(r.channel,r.root,r.scope_revision)
            OR (t.channel,t.root,t.scope_revision)=(d.channel,d.root,d.target_revision)))
        RETURNING d.run_id,d.expires_at)
        UPDATE queue_runs r SET token=NULL,lease_until=NULL,ready_at=m.expires_at,
            stage=CASE WHEN $4='closed' THEN 'cancelled' ELSE r.stage END,
            text=CASE WHEN $4='closed' THEN '' ELSE r.text END
        FROM moved m WHERE r.id=m.run_id AND r.token=$2 AND r.lease_until>clock_timestamp()")
        .bind(id).bind(job.token).bind(from).bind(to).bind(draft).bind(continuing(&job.text))
        .execute(&mut *tx).await?;
    ensure!(updated.rows_affected() == 1, "handoff unavailable");
    tx.commit().await?;
    Ok(())
}

async fn original(client: &Client, job: &Job) -> Result<()> {
    let mut query = vec![
        ("channel", job.channel.as_str()),
        ("oldest", &job.ts),
        ("latest", &job.ts),
        ("inclusive", "true"),
        ("limit", "2"),
    ];
    let method = if job.ts == job.root {
        "conversations.history"
    } else {
        query.push(("ts", &job.root));
        "conversations.replies"
    };
    let page = read(client.get(method).query(&query)).await?;
    let mut matches = page["messages"]
        .as_array()
        .ok_or(Unavailable)?
        .iter()
        .filter(|m| m["ts"] == job.ts);
    let m = matches.next().ok_or(Unavailable)?;
    let marker = format!("<@{}>", client.config.bot_user_id);
    let text = m["text"].as_str().ok_or(Unavailable)?;
    ensure!(
        matches.next().is_none()
            && m["type"] == "message"
            && m["user"] == job.actor
            && m["thread_ts"].as_str().unwrap_or(&job.ts) == job.root
            && m["edited"].is_null()
            && m["deleted_ts"].is_null()
            && m["hidden"] != true
            && m["bot_id"].is_null()
            && m["subtype"].is_null()
            && m["app_id"].is_null()
            && text.contains(&marker)
            && text.replace(&marker, " ").trim() == job.text,
        Unavailable
    );
    Ok(())
}

async fn preview(app: &App, job: &Job, client: &Client) -> Result<()> {
    original(client, job).await?;
    let (reference, target) = prepare(app, job, client).await.ok_or(Unavailable)?;
    let id = reference.0;
    let finding:Option<String>=sqlx::query_scalar("SELECT prior.answer FROM queue_runs r
        JOIN queue_runs prior USING(team_id,generation,channel,root,scope_revision)
        WHERE r.id=$1 AND prior.stage='sent' AND prior.reply_seq<r.cutoff AND prior.grants=r.grants
        AND prior.evidence_epoch IS NULL AND prior.handoff_evidence AND prior.recalled='[]' AND prior.proposal IS NULL AND prior.watch_parent IS NULL
        AND prior.ts NOT LIKE 'button:%' AND prior.expires_at>now()
        AND $2 ORDER BY prior.reply_seq DESC LIMIT 1")
        .bind(job.id).bind(target.equivalent).fetch_optional(&app.db).await?;
    let resume = continuing(&job.text);
    let evidence = json!({"linked_question":target.question["text"],"destination":target.context,"finding":finding});
    let text =
        crate::providers::openrouter::handoff(app, job, target.revision, evidence, resume).await?;
    let target = reference
        .lookup(app, job, client)
        .await
        .ok_or(Unavailable)?;
    let link = source(app, job).await.ok_or(Unavailable)?;
    let mode = if resume {
        "Continue the investigation"
    } else {
        "Reply once"
    };
    let url = format!(
        "https://{}/archives/{}/p{}",
        link.host,
        target.channel,
        link.ts.replace('.', "")
    );
    let body = json!({"channel":job.channel,"user":job.actor,"thread_ts":job.root,"blocks":[
        {"type":"section","text":{"type":"mrkdwn","text":format!("{mode} in <#{}> · <{url}|linked question> · thread {}",target.channel,target.root)}},
        block(id,&text),
        {"type":"actions","block_id":format!("approval:{id}"),"elements":[
            {"type":"button","style":"primary","action_id":"handoff_send","value":id,"text":{"type":"plain_text","text":"Send"}},
            {"type":"button","action_id":"handoff_cancel","value":id,"text":{"type":"plain_text","text":"Cancel"}}]}]});
    let draft = visuals::seal(&app.config, id, "handoff", text.as_bytes())?;
    transition(app, job, id, "resolved", "preview", Some(draft)).await?;
    read(client.api_post("chat.postEphemeral").json(&body)).await?;
    Ok(())
}

async fn send(app: &App, job: &Job, client: &Client, id: Uuid, draft: &[u8]) -> Result<()> {
    original(client, job).await?;
    let target = Reference(id)
        .lookup(app, job, client)
        .await
        .ok_or(Unavailable)?;
    let text = decode(app, id, draft)?;
    let body = json!({"channel":target.channel,"thread_ts":target.root,"blocks":[block(id,&text)],
        "unfurl_links":false,"unfurl_media":false,"reply_broadcast":false});
    transition(app, job, id, "approved", "reconcile", None).await?;
    // A lost response leaves the marker in place for the authenticated bot echo.
    let result = super::super::request(client.api_post("chat.postMessage").json(&body)).await;
    match result.map(|(status, data)| super::super::delivery(status, &data, &target.channel)) {
        Ok(Delivery::Sent(ts)) => {
            echo(
                &app.db,
                &job.team_id,
                job.generation,
                &target.channel,
                &target.root,
                id,
                &ts,
            )
            .await?;
        }
        Ok(outcome @ (Delivery::Retry | Delivery::Rejected)) => {
            let retry = matches!(outcome, Delivery::Retry);
            sqlx::query("WITH failed AS (UPDATE handoff_destinations SET state=$2 WHERE id=$1 AND state='reconcile' RETURNING run_id)
                UPDATE queue_runs SET ready_at=now()+interval '5 seconds' WHERE id IN (SELECT run_id FROM failed)")
                .bind(id).bind(if retry {"approved"} else {"cancelled"}).execute(&app.db).await?;
        }
        _ => (),
    }
    Ok(())
}

pub(super) async fn handle_with(app: &App, job: &Job, client: &Client) -> Result<()> {
    type Entry = (Uuid, String, Option<Vec<u8>>, Option<String>);
    let row: Option<Entry> =
        sqlx::query_as("SELECT id,state,draft,reply_ts FROM handoff_destinations WHERE run_id=$1")
            .bind(job.id)
            .fetch_optional(&app.db)
            .await?;
    let Some((id, state, draft, reply_ts)) = row else {
        return preview(app, job, client).await;
    };
    match state.as_str() {
        "resolved" => preview(app, job, client).await,
        "approved" => send(app, job, client, id, &draft.ok_or(Unavailable)?).await,
        "sent" => {
            let target = Reference(id)
                .lookup(app, job, client)
                .await
                .ok_or(Unavailable)?;
            let link = source(app, job).await.ok_or(Unavailable)?;
            let ts = reply_ts.ok_or(Unavailable)?.replace('.', "");
            let receipt = format!(
                "Sent. https://{}/archives/{}/p{ts}?thread_ts={}&cid={}",
                link.host, target.channel, target.root, target.channel
            );
            transition(app, job, id, "sent", "closed", None).await?;
            app.slack
                .ephemeral(&job.channel, &job.actor, Some(&job.root), &receipt)
                .await
        }
        _ => queue::cancel(app, job).await,
    }
}

pub(crate) async fn handle(app: &App, job: &Job) -> Result<()> {
    if worker::authorized(app, job, &[Operation::SlackRead, Operation::Deliver])
        .await
        .is_err()
    {
        return queue::cancel(app, job).await;
    }
    let client = super::super::new(app.http.clone(), app.config.clone());
    if handle_with(app, job, &client).await.is_err()
        && queue::live_workspace(app, job).await.is_ok()
    {
        queue::cancel(app, job).await?;
        app.slack
            .ephemeral(
                &job.channel,
                &job.actor,
                Some(&job.root),
                "I couldn't verify this handoff. Please check access and request a new preview.",
            )
            .await?;
    }
    Ok(())
}
