use super::*;
use crate::{Delivery, actions::Outcome};
use sqlx::types::Json;

/// Version one is only dispatched inline by the consuming read lease. Never
/// retry progress: a terminal outcome supersedes it, even after a timeout.
pub(crate) async fn update(app: &App, job: &Job) -> Result<Delivery> {
    let version: i16 = if job.stage == Stage::Read { 1 } else { 2 };
    let (ts, outcome): (String, Option<Json<Outcome>>) = sqlx::query_as(
        "SELECT edit_ts,edit_outcome FROM queue_runs
         WHERE id=$1 AND token=$2 AND stage=$3 AND edit_version=$4
           AND team_id=$5 AND generation=$6 AND channel=$7 AND root=$8 AND actor=$9
           AND lease_until>clock_timestamp() AND expires_at>clock_timestamp()",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(job.stage.as_str())
    .bind(version)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(&job.actor)
    .fetch_one(&app.db)
    .await?;
    let body = crate::slack::proposal_update(job, &ts, outcome.as_deref())?;
    Ok(app.slack.update(&body).await)
}

/// Persist the verified result and release the read lease in one transition.
/// The Slack delivery worker can only read this receipt.
pub(crate) async fn finish(app: &App, job: &Job, outcome: Outcome) -> Result<()> {
    let result = sqlx::query(
        "UPDATE queue_runs r SET edit_version=2,edit_outcome=$3,stage='send',
            answer='',attempts=0,ready_at=now(),token=NULL,lease_until=NULL
         FROM channel_workspace w WHERE r.id=$1 AND r.token=$2 AND r.stage='read'
           AND r.edit_version=1 AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
           AND w.active AND (w.team_id,w.generation,w.channel,w.scope_revision)
               =(r.team_id,r.generation,r.channel,r.scope_revision)",
    ).bind(job.id).bind(job.token).bind(Json(outcome)).execute(&app.db).await?;
    ensure!(result.rows_affected() == 1, "edit lease lost");
    Ok(())
}
