//! The visible line in a thread that waits for one person. The request itself
//! is a message only that person can see, and Slack shows such a message only
//! in a thread that already has replies. The line carries no details.
use crate::{App, Job, queue};
use anyhow::Result;
use uuid::Uuid;

/// Call before the private message. Without the line the request still goes out.
pub(crate) async fn announce(app: &App, job: &Job) -> Result<()> {
    let posted: Option<String> =
        sqlx::query_scalar("SELECT waiting_ts FROM queue_runs WHERE id=$1")
            .bind(job.id)
            .fetch_one(&app.db)
            .await?;
    if posted.is_some() {
        return Ok(());
    }
    let text = format!(
        "⏳ Waiting for <@{}>. Only they can see my request in this thread. If it is gone, ask me again.",
        job.actor
    );
    match queue::guard(app, job, app.slack.waiting_line(job, None, &text)).await? {
        Some(ts) => {
            sqlx::query("UPDATE queue_runs SET waiting_ts=$3 WHERE id=$1 AND token=$2")
                .bind(job.id)
                .bind(job.token)
                .bind(ts)
                .execute(&app.db)
                .await?;
        }
        None => tracing::warn!(
            event = "slack.waiting",
            outcome = "failed",
            run_id = %job.id,
            "waiting line not posted"
        ),
    }
    Ok(())
}

/// The person answered, or time ran out. A run that asks again right away
/// takes the line over instead.
pub(crate) async fn settle(app: &App, job: &Job, origin: Uuid, expired: bool) {
    let again = origin != job.id && job.proposal.is_some();
    let taken: Result<Option<String>, _> = sqlx::query_scalar(
        "WITH line AS (SELECT id,waiting_ts FROM queue_runs WHERE id=$1 AND waiting_ts IS NOT NULL FOR UPDATE),
              cleared AS (UPDATE queue_runs r SET waiting_ts=NULL FROM line WHERE r.id=line.id),
              moved AS (UPDATE queue_runs r SET waiting_ts=line.waiting_ts FROM line WHERE $3 AND r.id=$2)
         SELECT waiting_ts FROM line",
    )
    .bind(origin)
    .bind(job.id)
    .bind(again)
    .fetch_optional(&app.db)
    .await;
    if again {
        return;
    }
    if let Ok(Some(ts)) = taken {
        let text = if expired {
            format!("⌛ My request to <@{}> expired.", job.actor)
        } else {
            format!("☑️ <@{}> answered my request.", job.actor)
        };
        let _ = app.slack.waiting_line(job, Some(&ts), &text).await;
    }
}
