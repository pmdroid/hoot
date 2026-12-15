//! The worker owns both futures. Dropping it during shutdown also stops renewal.
use std::time::Duration;

use anyhow::Result;
use tokio::time::{Instant, sleep_until, timeout};

use crate::{App, Job};

const HEARTBEAT: Duration = Duration::from_secs(10);
const DB_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn renew(app: &App, job: &Job) -> sqlx::Result<Option<f64>> {
    if job.team_id != app.config.team_id || job.generation != app.config.generation {
        return Ok(None);
    }
    // Take the lock before sampling time. A statement that waited behind a
    // lock must never extend an already expired token, even if it is unchanged.
    sqlx::query_scalar(
        "WITH owned AS MATERIALIZED (
            SELECT id,lease_until,expires_at FROM queue_runs WHERE id=$1 AND token=$2 AND stage=$3
              AND team_id=$4 AND generation=$5 AND channel=$6 AND scope_revision=$7
            FOR UPDATE
         )
         UPDATE queue_runs r
            SET lease_until=least(clock_timestamp()+interval '30 seconds',r.expires_at,$8)
           FROM owned, channel_workspace w
          WHERE r.id=owned.id AND r.token=$2 AND r.stage=$3
            AND w.active AND (w.team_id,w.generation,w.channel,w.scope_revision)
                = (r.team_id,r.generation,r.channel,r.scope_revision)
            AND owned.lease_until>clock_timestamp() AND owned.expires_at>clock_timestamp()
            AND $8>clock_timestamp()
         RETURNING extract(epoch FROM r.lease_until-clock_timestamp())::float8",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(job.stage.as_str())
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&job.channel)
    .bind(job.scope_revision)
    .bind(job.deadline)
    .fetch_optional(&app.db)
    .await
}

pub(crate) async fn guard<T>(app: &App, job: &Job, work: impl Future<Output = T>) -> Result<T> {
    run(app, job, work, sleep_until).await
}

pub(super) async fn run<T, Wait: Future<Output = ()>>(
    app: &App,
    job: &Job,
    work: impl Future<Output = T>,
    wait: impl Fn(Instant) -> Wait,
) -> Result<T> {
    tokio::pin!(work);
    loop {
        // Check before first poll and after scheduler stalls. Pause work while
        // PostgreSQL is unavailable. Never run a delayed tick to catch up.
        let start = Instant::now();
        let reason = match timeout(DB_TIMEOUT, renew(app, job)).await {
            Err(_) => "renew_timeout",
            Ok(Err(_)) => "renew_database",
            Ok(Ok(None)) => "lease_or_scope_lost",
            Ok(Ok(Some(seconds))) => {
                let until = start + Duration::from_secs_f64(seconds.max(0.0));
                if Instant::now() >= until {
                    "lease_deadline"
                } else {
                    tokio::select! {
                        biased;
                        _ = wait(until.min(start + HEARTBEAT)) => continue,
                        result = &mut work => return Ok(result),
                    }
                }
            }
        };
        tracing::warn!(
            event = "queue.lease",
            outcome = "lost",
            reason,
            "lease renewal stopped"
        );
        anyhow::bail!("job lease lost")
    }
}
