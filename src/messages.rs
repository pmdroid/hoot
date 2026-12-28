use crate::{App, Delivery, EditDelivery, Job, policy::Operation, queue};
use anyhow::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

pub(crate) const MAX_CHARS: usize = 3000;
const PACE: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Done(String),
    Refused(&'static str),
}

fn hash(text: &str) -> Vec<u8> {
    Sha256::digest(text.as_bytes()).to_vec()
}

fn fits(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= MAX_CHARS
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

async fn pace(app: &App, channel: &str) -> Result<()> {
    let since: Option<f64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM clock_timestamp()-max(changed_at))::float8
         FROM slack_messages WHERE channel=$1",
    )
    .bind(channel)
    .fetch_one(&app.db)
    .await?;
    if let Some(since) = since {
        let left = PACE.as_secs_f64() - since.max(0.0);
        if left > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(left)).await;
        }
    }
    Ok(())
}

pub(crate) async fn post(app: &App, job: &Job, text: &str) -> Result<Outcome> {
    if !fits(text) {
        return Ok(Outcome::Refused("text must be 1 to 3000 characters"));
    }
    crate::worker::authorized(app, job, &[Operation::Deliver]).await?;
    if !Box::pin(crate::sandbox::policy::repositories_readable(app, job)).await {
        return Ok(Outcome::Refused("repository access changed"));
    }
    pace(app, &job.channel).await?;
    let (id, first) = (Uuid::new_v4(), hash(text));
    let marked = sqlx::query(
        "INSERT INTO slack_messages (id,run_id,channel,root,kind,content_hash,first_hash)
         SELECT $3,$1,$4,$5,'interim',$6,$6 WHERE EXISTS (SELECT 1 FROM queue_runs r WHERE r.id=$1 AND r.token=$2
            AND r.stage='read' AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp())
         ON CONFLICT (run_id,first_hash) DO NOTHING",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(id)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(&first)
    .execute(&app.db)
    .await?
    .rows_affected();
    if marked == 0 {
        let earlier: Option<Option<String>> =
            sqlx::query_scalar("SELECT ts FROM slack_messages WHERE run_id=$1 AND first_hash=$2")
                .bind(job.id)
                .bind(&first)
                .fetch_optional(&app.db)
                .await?;
        return Ok(match earlier {
            Some(Some(ts)) => Outcome::Done(ts),
            Some(None) => Outcome::Refused("already sent once without confirmation"),
            None => Outcome::Refused("this run has ended"),
        });
    }
    let body = json!({"channel":job.channel,"thread_ts":job.root,"text":text,
        "mrkdwn":false,"parse":"none","unfurl_links":false,"unfurl_media":false});
    match queue::guard(app, job, app.slack.plan_post(&body)).await? {
        Delivery::Sent(ts) => {
            sqlx::query("UPDATE slack_messages SET ts=$2,changed_at=clock_timestamp() WHERE id=$1")
                .bind(id)
                .bind(&ts)
                .execute(&app.db)
                .await?;
            Ok(Outcome::Done(ts))
        }
        Delivery::Rejected | Delivery::Retry => {
            sqlx::query("DELETE FROM slack_messages WHERE id=$1")
                .bind(id)
                .execute(&app.db)
                .await?;
            Ok(Outcome::Refused("Slack did not accept the message"))
        }
        Delivery::Uncertain => Ok(Outcome::Refused("Slack did not confirm the message")),
    }
}

fn edited(text: &str, note: &str, was: Option<&str>) -> Value {
    let was = was
        .filter(|was| !was.trim().is_empty())
        .map(|was| format!("~{}~ ", escaped(was.trim())))
        .unwrap_or_default();
    json!([
        {"type":"section","text":{"type":"plain_text","text":text,"emoji":true}},
        {"type":"context","elements":[{"type":"mrkdwn",
            "text":format!("Edited: {was}{}", escaped(note.trim()))}]}
    ])
}

pub(crate) async fn edit(
    app: &App,
    job: &Job,
    handle: &str,
    text: &str,
    note: &str,
    was: Option<&str>,
) -> Result<Outcome> {
    if !fits(text) || !fits(note) || note.chars().count() > 300 {
        return Ok(Outcome::Refused(
            "text must be 1 to 3000 characters and note 1 to 300",
        ));
    }
    if was.is_some_and(|was| was.chars().count() > 300) {
        return Ok(Outcome::Refused("was must be at most 300 characters"));
    }
    crate::worker::authorized(app, job, &[Operation::Deliver]).await?;
    if !Box::pin(crate::sandbox::policy::repositories_readable(app, job)).await {
        return Ok(Outcome::Refused("repository access changed"));
    }
    pace(app, &job.channel).await?;
    let owned: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM slack_messages WHERE run_id=$1 AND ts=$3 AND EXISTS (SELECT 1 FROM queue_runs r WHERE r.id=$1 AND r.token=$2
            AND r.stage='read' AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp())",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(handle)
    .fetch_optional(&app.db)
    .await?;
    let Some(id) = owned else {
        return Ok(Outcome::Refused(
            "this run has no confirmed message with that handle",
        ));
    };
    let body = json!({"channel":job.channel,"ts":handle,"text":text,
        "blocks":edited(text, note, was),"parse":"none"});
    match queue::guard(app, job, app.slack.update(&body)).await? {
        EditDelivery::Applied(_) => {
            sqlx::query(
                "UPDATE slack_messages SET version=version+1,content_hash=$2,
                    edited_at=clock_timestamp(),changed_at=clock_timestamp() WHERE id=$1",
            )
            .bind(id)
            .bind(hash(text))
            .execute(&app.db)
            .await?;
            Ok(Outcome::Done(handle.to_owned()))
        }
        _ => Ok(Outcome::Refused("Slack did not apply the edit")),
    }
}

#[cfg(test)]
mod tests;
