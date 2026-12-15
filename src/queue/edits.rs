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

/// A timer and a decision consume the same row. Keep the original receipt
/// intact and give the edit exactly the remaining lifetime of its target.
pub(crate) async fn sweep(app: &App) -> Result<()> {
    sqlx::query(
        "WITH due AS (
           SELECT r.id FROM queue_runs r
           JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
           WHERE w.active AND r.team_id=$1 AND r.generation=$2 AND r.stage='sent'
             AND r.proposal IS NOT NULL AND r.consumed_at IS NULL AND r.reply_ts<>r.root
             AND r.proposal_until<=now() AND r.expires_at>now()
           ORDER BY r.proposal_until,r.id LIMIT 16 FOR UPDATE OF r SKIP LOCKED
         ), expired AS (
           UPDATE queue_runs r SET consumed_at=clock_timestamp()
           FROM due WHERE r.id=due.id AND r.consumed_at IS NULL RETURNING r.*
         )
         INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,
           text,cutoff,model_revision,model,tools,org,project,project_id,environment,
           stage,answer,expires_at,edit_of,edit_ts,edit_version,edit_outcome)
         SELECT gen_random_uuid(),team_id,generation,channel,root,scope_revision,actor,
           'expiry:'||id,'',cutoff,model_revision,model,tools,org,project,project_id,environment,
           'send','',expires_at,id,reply_ts,2,$3 FROM expired",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(Json(Outcome::Expired))
    .execute(&app.db)
    .await?;

    // An interrupted decision cannot re-enter read, even on its last attempt.
    // Broker receipts contain status only, never reconstruct provider details.
    sqlx::query(
        "WITH stale AS (
           SELECT r.id FROM queue_runs r WHERE r.team_id=$1 AND r.generation=$2
             AND r.stage='read' AND r.edit_version=1 AND r.expires_at>now()
             AND (r.lease_until IS NULL OR r.lease_until<=now())
           ORDER BY r.lease_until LIMIT 16 FOR UPDATE SKIP LOCKED
         )
         UPDATE queue_runs r SET stage='send',answer='',edit_version=2,
           token=NULL,lease_until=NULL,attempts=0,ready_at=now(),
           edit_outcome=CASE
             WHEN btrim(r.text) ~ '^cancel[[:space:]]' THEN $3::jsonb
             WHEN r.watch IS NOT NULL THEN $4::jsonb
             ELSE CASE (SELECT status FROM plugin_write_receipts
                        WHERE team_id=r.team_id AND receipt_id=r.edit_of::text)
               WHEN 'succeeded' THEN $5::jsonb WHEN 'failed' THEN $6::jsonb
               ELSE $7::jsonb END END
         FROM stale WHERE r.id=stale.id",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(Json(Outcome::Cancelled))
    .bind(Json(Outcome::Started))
    .bind(Json(Outcome::Succeeded {
        label: None,
        title: None,
        identifier: None,
        link: None,
    }))
    .bind(Json(Outcome::Failed))
    .bind(Json(Outcome::Unknown))
    .execute(&app.db)
    .await?;
    Ok(())
}
