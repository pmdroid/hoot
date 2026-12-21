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

/// The local paused bit also suppresses a shared answer after a privately
/// delivered terminal clarification. Distinguish it from a parked receipt.
pub(super) async fn cancelled_without_continuation(app: &App, job: &Job) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM queue_runs
         WHERE id=$1 AND stage='cancelled' AND mcp_ticket IS NULL)",
    )
    .bind(job.id)
    .fetch_one(&app.db)
    .await
    .unwrap_or(false)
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

/// Content-free stages use the same lease as lifecycle writes.
pub(super) async fn phase(app: &App, job: &Job, label: &str) -> bool {
    let state = if label.is_empty() {
        "active"
    } else {
        "processing"
    };
    matches!(
        write_once(app, job, state, Some(label)).await,
        Write::Confirmed | Write::Unchanged
    )
}

enum Write {
    Confirmed,
    Unchanged,
    Busy,
    Unconfirmed,
}

async fn set_with(app: &App, job: &Job, state: &str, exclude: Option<Uuid>) {
    let attempt = write_once(app, job, state, None).await;
    if matches!(attempt, Write::Unconfirmed | Write::Busy) {
        // A timeout is ambiguous. Keep its claim as a short cooldown so a
        // duplicate caller cannot hammer Slack or treat the state as confirmed.
        // Try only once, and retry the *current* desired state, not the old one.
        tokio::time::sleep(Duration::from_millis(550)).await;
        let next = desired(app, job, exclude).await;
        let _ = write_once(app, job, next, None).await;
    } else if matches!(attempt, Write::Confirmed) {
        let next = desired(app, job, exclude).await;
        if next != state {
            let _ = write_once(app, job, next, None).await;
        }
    }
}

async fn write_once(app: &App, job: &Job, state: &str, label: Option<&str>) -> Write {
    if !matches!(state, "active" | "processing" | "suspended") {
        return Write::Busy;
    }
    let token = Uuid::new_v4();
    let mut tx = match app.db.begin().await {
        Ok(tx) => tx,
        Err(_) => return Write::Busy,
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
            return Write::Busy;
        }
        if old == state && claim.is_none() && label.is_none() {
            let _ = tx.commit().await;
            return Write::Unchanged;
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
            return Write::Busy;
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
        return Write::Busy;
    }
    if tx.commit().await.is_err() {
        return Write::Busy;
    }
    let result = timeout(Duration::from_secs(1), async {
        match label {
            Some(label) => app.slack.working(job, label).await,
            None => app.slack.agent_status(job, state).await,
        }
    })
    .await;
    let confirmed = matches!(result, Ok(Ok(())));
    if !confirmed {
        tracing::debug!(
            event = "slack.session_status",
            outcome = "unavailable",
            reason = "write_failed",
            state,
            "session status unavailable"
        );
    }
    // A non-null claim never represents a confirmed state, even when its
    // cooldown has expired. Fence all completions by the exact claim.
    let _ = sqlx::query(
        "UPDATE slack_thread_status
         SET claim=CASE WHEN $6 THEN NULL ELSE claim END,
             claim_until=CASE WHEN $6 THEN NULL ELSE clock_timestamp()+interval '500 milliseconds' END,
             updated_at=clock_timestamp()
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND claim=$5",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(token)
    .bind(confirmed)
    .execute(&app.db)
    .await;
    if confirmed {
        Write::Confirmed
    } else {
        Write::Unconfirmed
    }
}
