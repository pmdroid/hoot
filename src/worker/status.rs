//! Native Slack agent-session status, serialized per thread in PostgreSQL.
//! Only bounded lifecycle states are stored or logged; no labels or content.
use crate::{App, Job};
use anyhow::Result;
use tokio::time::{Duration, timeout};
use uuid::Uuid;

async fn desired(app: &App, job: &Job, exclude: Option<Uuid>) -> &'static str {
    let row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT
           EXISTS(SELECT 1 FROM queue_runs r
             JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
             WHERE r.team_id=$1 AND r.generation=$2 AND r.channel=$3 AND r.root=$4
               AND r.scope_revision=$5 AND w.active AND r.expires_at>now() AND r.admitted
               AND ($6::uuid IS NULL OR r.id<>$6)
               AND r.stage IN ('read','send','reconcile')
               AND r.mcp_ticket IS NULL
               AND (r.proposal IS NULL OR r.proposal_until<=clock_timestamp())),
           EXISTS(SELECT 1 FROM queue_runs r
             JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
             WHERE r.team_id=$1 AND r.generation=$2 AND r.channel=$3 AND r.root=$4
               AND r.scope_revision=$5 AND w.active AND r.expires_at>now()
               AND (($6::uuid IS NULL OR r.id<>$6) AND (
                 (r.mcp_ticket IS NOT NULL AND r.mcp_until>clock_timestamp())
                 OR (r.stage IN ('read','send','reconcile','sent') AND r.consumed_at IS NULL
                   AND r.proposal IS NOT NULL AND r.proposal_until>clock_timestamp()))))",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(job.scope_revision)
    .bind(exclude)
    .fetch_optional(&app.db)
    .await
    .ok()
    .flatten();
    match row {
        Some((true, _)) => "processing",
        Some((false, true)) => "suspended",
        _ => "active",
    }
}

pub(crate) async fn reconcile(app: &App, job: &Job) -> Result<()> {
    let state = desired(app, job, Some(job.id)).await;
    set_with(app, job, state, Some(job.id)).await;
    Ok(())
}

pub(crate) async fn current_waiting(app: &App, job: &Job) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM queue_runs WHERE id=$1 AND token=$2
           AND ((proposal IS NOT NULL AND proposal_until>clock_timestamp())
             OR (mcp_ticket IS NOT NULL AND mcp_until>clock_timestamp())))",
    )
    .bind(job.id)
    .bind(job.token)
    .fetch_one(&app.db)
    .await
    .unwrap_or(false)
}

/// Recheck the live thread state after a slow call and serialize transitions
/// with a short row lease. Failure is cosmetic and never fails the answer.
pub(crate) async fn set(app: &App, job: &Job, state: &str) {
    set_with(app, job, state, None).await;
}

/// Update the persisted last-written state after the legacy/current label path
/// already delivered the native status. No extra Slack call.
pub(crate) async fn note(app: &App, job: &Job, state: &str) {
    let _ = sqlx::query(
        "INSERT INTO slack_thread_status(team_id,generation,channel,root,status,updated_at)
         VALUES($1,$2,$3,$4,$5,clock_timestamp())
         ON CONFLICT(team_id,generation,channel,root) DO UPDATE
           SET status=excluded.status,claim=NULL,claim_until=NULL,updated_at=clock_timestamp()",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(state)
    .execute(&app.db)
    .await;
}

async fn set_with(app: &App, job: &Job, state: &str, exclude: Option<Uuid>) {
    if !matches!(state, "active" | "processing" | "suspended") {
        return;
    }
    let token = Uuid::new_v4();
    let mut tx = match app.db.begin().await {
        Ok(tx) => tx,
        Err(_) => return,
    };
    let existing: Option<(String, Option<Uuid>, Option<chrono::DateTime<chrono::Utc>>)> =
        sqlx::query_as(
            "SELECT status,claim,claim_until FROM slack_thread_status
             WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 FOR UPDATE",
        )
        .bind(&job.team_id)
        .bind(job.generation)
        .bind(&job.channel)
        .bind(&job.root)
        .fetch_optional(&mut *tx)
        .await
        .ok()
        .flatten();
    if let Some((old, claim, until)) = existing {
        if claim.is_some() && until.is_some_and(|u| u > chrono::Utc::now()) {
            let _ = tx.commit().await;
            return;
        }
        if old == state && claim.is_none() {
            let _ = tx.commit().await;
            return;
        }
        let updated = sqlx::query(
            "UPDATE slack_thread_status SET status=$5,claim=$6,
                claim_until=clock_timestamp()+interval '3 seconds',
                revision=revision+1,updated_at=clock_timestamp()
             WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4
               AND (claim IS NULL OR claim_until<=clock_timestamp())",
        )
        .bind(&job.team_id)
        .bind(job.generation)
        .bind(&job.channel)
        .bind(&job.root)
        .bind(state)
        .bind(token)
        .execute(&mut *tx)
        .await;
        if !matches!(updated, Ok(r) if r.rows_affected() == 1) {
            let _ = tx.commit().await;
            return;
        }
    } else if sqlx::query(
        "INSERT INTO slack_thread_status(team_id,generation,channel,root,status,claim,claim_until)
         VALUES($1,$2,$3,$4,$5,$6,clock_timestamp()+interval '3 seconds')",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(state)
    .bind(token)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        let _ = tx.commit().await;
        return;
    }
    if tx.commit().await.is_err() {
        return;
    }
    let result = timeout(Duration::from_secs(1), app.slack.agent_status(job, state)).await;
    if !matches!(result, Ok(Ok(()))) {
        tracing::debug!(
            event = "slack.session_status",
            outcome = "unavailable",
            reason = "write_failed",
            state,
            "session status unavailable"
        );
    }
    let _ = sqlx::query(
        "UPDATE slack_thread_status SET claim=NULL,claim_until=NULL,updated_at=clock_timestamp()
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND claim=$5",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(token)
    .execute(&app.db)
    .await;
    let next = desired(app, job, exclude).await;
    if next != state {
        Box::pin(set_with(app, job, next, exclude)).await;
    }
}
