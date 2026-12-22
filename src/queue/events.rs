//! Queue wake-ups. Triggers (migration 0095) notify when queue work appears
//! and one listener per process turns that into worker wake-ups. A
//! notification is only a hint and never an authorization: a woken worker
//! runs the same claim as a polling one. Workers also wake for work that
//! becomes due by time and on a slow poll, and poll quickly again whenever
//! this process is not known to be listening.
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use sqlx::{
    PgPool,
    postgres::{PgListener, PgPoolOptions},
};
use tokio::{
    sync::{Notify, futures::Notified, watch},
    time::{Instant, sleep, sleep_until, timeout},
};

use crate::App;

/// The channel the triggers of migration 0095 notify.
const CHANNEL: &str = "hoot_queue";
/// The poll interval while this process cannot listen, as before LISTEN.
pub(crate) const FAST_POLL: Duration = Duration::from_millis(400);
/// The poll interval while listening. It bounds the delay of work that
/// neither a notification nor the due timer announces.
pub(crate) const SLOW_POLL: Duration = Duration::from_secs(5);
/// A due time this close is not worth a shorter sleep.
const MIN_WAIT: Duration = Duration::from_millis(10);
/// How often a notification is sent through the pool to prove that this
/// listener still receives them, and how long its echo may take.
const PROBE_EVERY: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// The wake-up state the workers of one process share.
#[derive(Default)]
pub(crate) struct Wake {
    ready: Notify,
    listening: AtomicBool,
}

impl Wake {
    /// Wake one idle worker. With none idle, the next worker to go idle looks
    /// once more first, so a wake-up between its claim and its wait is kept.
    /// A worker that claims a run passes the wake-up on, so several runs
    /// behind one notification still reach every idle worker.
    pub(crate) fn notify_one(&self) {
        self.ready.notify_one();
    }

    pub(crate) fn notified(&self) -> Notified<'_> {
        self.ready.notified()
    }

    /// Whether a notification sent now would reach this process.
    pub(crate) fn listening(&self) -> bool {
        self.listening.load(Ordering::Acquire)
    }

    /// Returns the previous state. Idle workers are sleeping on the slow
    /// poll when listening stops, so wake them all to poll quickly.
    fn set_listening(&self, listening: bool) -> bool {
        let before = self.listening.swap(listening, Ordering::AcqRel);
        if before && !listening {
            self.ready.notify_waiters();
        }
        before
    }
}

/// When queue work next becomes due by time alone: a retry or delayed start,
/// a lease or proposal that expires, a scheduled wake or a paced plan update.
/// Times already past are left out, because the poll that follows this read
/// handles them. Read it before that poll, never after: work that becomes due
/// between the two would otherwise be missed until the slow poll.
pub(crate) async fn due(app: &App) -> Option<Instant> {
    let ms: Option<f64> = sqlx::query_scalar(
        "SELECT (1000*extract(epoch FROM min(due)-clock_timestamp()))::float8 FROM (
           SELECT greatest(ready_at,coalesce(lease_until,ready_at)) AS due FROM queue_runs
            WHERE team_id=$1 AND generation=$2 AND stage IN ('read','send','reconcile')
              AND expires_at>now()
           UNION ALL
           SELECT proposal_until FROM queue_runs
            WHERE team_id=$1 AND generation=$2 AND stage='sent' AND proposal IS NOT NULL
              AND consumed_at IS NULL AND expires_at>now()
           UNION ALL
           SELECT due_at FROM thread_wakes WHERE team_id=$1 AND generation=$2
           UNION ALL
           SELECT t FROM queue_plans p, LATERAL (VALUES (p.ready_at),(p.claim_until),
              (p.created_at+$3::bigint*interval '1 millisecond')) v(t)
            WHERE p.team_id=$1 AND p.generation=$2 AND p.expires_at>now()
              AND p.state IN ('active','waiting','done','stopped','failed')
              AND p.delivered_revision<p.revision
         ) s WHERE due>clock_timestamp()",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(crate::plan::GATE.as_millis() as i64)
    .fetch_one(&app.db)
    .await
    // The poll that follows reports an unavailable database.
    .ok()
    .flatten();
    // The statement ran before this instant, so the timer cannot fire early.
    ms.map(|ms| Instant::now() + Duration::from_secs_f64(ms.clamp(0.0, 86_400_000.0) / 1000.0))
}

/// How long an idle worker waits without a wake-up, and what woke it then.
pub(crate) fn wait(app: &App, due: Option<Instant>) -> (Duration, &'static str) {
    let poll = if app.work_ready.listening() {
        SLOW_POLL
    } else {
        FAST_POLL
    };
    match due.map(|at| at.saturating_duration_since(Instant::now()).max(MIN_WAIT)) {
        Some(wait) if wait < poll => (wait, "due"),
        _ => (poll, "poll"),
    }
}

/// Listen until drained. The listener keeps one connection for the life of
/// the process, so it gets its own instead of one from the request pool.
pub async fn listen(app: App, mut drain: watch::Receiver<()>) {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(CONNECT_TIMEOUT)
        .connect_lazy(&app.config.database_url);
    match pool {
        Ok(pool) => listen_on(app, pool, drain).await,
        Err(_) => {
            tracing::warn!(
                event = "queue.listen",
                outcome = "polling",
                reason = "connect_failed",
                "queue notifications unavailable, workers poll"
            );
            let _ = drain.changed().await;
        }
    }
}

pub(crate) async fn listen_on(app: App, pool: PgPool, mut drain: watch::Receiver<()>) {
    let mut backoff = BACKOFF_MIN;
    // Report a change of state once, not every failed attempt.
    let mut reported = false;
    let mut recovered = false;
    loop {
        let reason = tokio::select! {
            biased;
            _ = drain.changed() => break,
            reason = session(&app, &pool, recovered) => reason,
        };
        if app.work_ready.set_listening(false) {
            backoff = BACKOFF_MIN;
            reported = false;
            recovered = true;
        }
        if !reported {
            reported = true;
            tracing::warn!(
                event = "queue.listen",
                outcome = "polling",
                reason,
                "queue notifications unavailable, workers poll"
            );
        }
        tokio::select! {
            biased;
            _ = drain.changed() => break,
            _ = sleep(backoff) => (),
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
    app.work_ready.set_listening(false);
}

/// One connection's lifetime. Returns why it stopped being usable.
async fn session(app: &App, pool: &PgPool, recovered: bool) -> &'static str {
    let Ok(Ok(mut listener)) = timeout(CONNECT_TIMEOUT, PgListener::connect_with(pool)).await
    else {
        return "connect_failed";
    };
    // Reconnecting is this loop's job, with its timeouts, backoff and state.
    listener.eager_reconnect(false);
    if !matches!(
        timeout(CONNECT_TIMEOUT, listener.listen(CHANNEL)).await,
        Ok(Ok(()))
    ) {
        return "listen_failed";
    }
    let own = format!("{}:{}", app.config.team_id, app.config.generation);
    // LISTEN succeeding proves little: a pooling proxy accepts it and then
    // delivers nothing, and a dead peer can stay silent. Workers trust the
    // listener only after a notification sent through the pool came back.
    let mut probe: Option<String> = None;
    let mut timer = Instant::now();
    loop {
        tokio::select! {
            received = listener.try_recv() => {
                let Ok(Some(notification)) = received else {
                    return "disconnected";
                };
                let payload = notification.payload();
                if payload == own {
                    app.work_ready.notify_one();
                } else if probe.as_deref() == Some(payload) {
                    probe = None;
                    timer = Instant::now() + PROBE_EVERY;
                    if !app.work_ready.set_listening(true) {
                        tracing::info!(
                            event = "queue.listen",
                            outcome = "listening",
                            reason = if recovered { "reconnected" } else { "connected" },
                            "queue notifications wake workers"
                        );
                        // Claim whatever was announced while nobody listened.
                        app.work_ready.notify_one();
                    }
                }
            }
            _ = sleep_until(timer) => {
                if probe.is_some() {
                    return "probe_timeout";
                }
                let nonce = format!("probe:{}", uuid::Uuid::new_v4());
                let sent = timeout(
                    PROBE_TIMEOUT,
                    sqlx::query("SELECT pg_notify($1,$2)")
                        .bind(CHANNEL)
                        .bind(&nonce)
                        .execute(&app.db),
                )
                .await;
                timer = Instant::now() + PROBE_TIMEOUT;
                // A probe that could not be sent says nothing about this
                // connection. Keep the current state and try again.
                if matches!(sent, Ok(Ok(_))) {
                    probe = Some(nonce);
                }
            }
        }
    }
}
