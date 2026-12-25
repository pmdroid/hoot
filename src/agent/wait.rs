//! The `wait` tool: a bounded pause inside one turn. The timer lives in this
//! process, reaches nothing and tells the model only how long it waited.
//!
//! A command that `shell` started in the run's sandbox may end it early: a
//! finished background command wakes the run so it can read the notice on
//! that tool result.
//!
//! A wait is refused, never shortened, when it would break a limit. Dropping
//! the run (a stop, a lost lease or the run's own cutoff) drops the timer, so
//! a wait ends at once with the run.
use crate::worker::{self, ProgressPhase};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};
use tokio::{sync::Semaphore, time::Instant};

/// Longest single wait.
pub(crate) const MAX_SECONDS: u64 = 60;
/// Waits one run may take.
pub(crate) const MAX_WAITS: usize = 5;
/// Tool time that must remain after a wait, before the reserved final answer.
const RESERVE: Duration = Duration::from_secs(10);
/// Runs that may be waiting at once in this Hoot instance.
const RUNS: usize = 4;

static WAITING: Semaphore = Semaphore::const_new(RUNS);

/// One run's waiting allowance.
pub(crate) struct Waits {
    slots: &'static Semaphore,
    /// When the run stops taking tool calls.
    cutoff: Instant,
    /// Total waiting this run may do: half its time limit.
    limit: Duration,
    used: Mutex<(usize, Duration)>,
}

impl Waits {
    pub(crate) fn new(cutoff: Instant, duration: Duration) -> Self {
        Self::with(&WAITING, cutoff, duration)
    }

    fn with(slots: &'static Semaphore, cutoff: Instant, duration: Duration) -> Self {
        Self {
            slots,
            cutoff,
            limit: duration / 2,
            used: Mutex::new((0, Duration::ZERO)),
        }
    }

    /// Wait `seconds`, or refuse with a fixed reason and no delay.
    #[cfg(test)]
    pub(crate) async fn wait(&self, seconds: u64) -> Value {
        self.wait_or(seconds, std::future::pending()).await
    }

    /// Wait `seconds` or until `wake` resolves, whichever is first, or
    /// refuse with a fixed reason and no delay. An early wake is charged as
    /// the whole wait, so waking never adds waiting time to the run.
    pub(crate) async fn wait_or(
        &self,
        seconds: u64,
        wake: impl std::future::Future<Output = ()>,
    ) -> Value {
        if !(1..=MAX_SECONDS).contains(&seconds) {
            return refused("invalid_seconds");
        }
        let pause = Duration::from_secs(seconds);
        let started = Instant::now();
        if started + pause + RESERVE > self.cutoff {
            return refused("too_close_to_time_limit");
        }
        let Ok(_slot) = self.slots.try_acquire() else {
            return refused("too_many_runs_waiting");
        };
        {
            // Charge the whole wait up front. A dropped wait ends the run.
            let mut used = self.used.lock().unwrap();
            if used.0 >= MAX_WAITS {
                return refused("wait_limit_reached");
            }
            if used.1 + pause > self.limit {
                return refused("waiting_budget_spent");
            }
            *used = (used.0 + 1, used.1 + pause);
        }
        worker::progress(ProgressPhase::Waiting);
        let woken = tokio::select! {
            () = tokio::time::sleep(pause) => false,
            () = wake => true,
        };
        tracing::info!(
            event = "agent.wait",
            outcome = if woken { "woken" } else { "ok" },
            elapsed_ms = started.elapsed().as_millis() as u64,
            "wait finished"
        );
        if woken {
            return json!({
                "waited_seconds": started.elapsed().as_secs(),
                "woken_by": "background_command_finished",
            });
        }
        json!({"waited_seconds": seconds})
    }
}

fn refused(reason: &'static str) -> Value {
    tracing::info!(
        event = "agent.wait",
        outcome = "refused",
        reason,
        "wait refused"
    );
    json!({"waited_seconds": 0, "refused": reason})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn slots(n: usize) -> &'static Semaphore {
        Box::leak(Box::new(Semaphore::new(n)))
    }

    fn run(slots: &'static Semaphore, cutoff: u64, duration: u64) -> Waits {
        Waits::with(
            slots,
            Instant::now() + Duration::from_secs(cutoff),
            Duration::from_secs(duration),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn waits_the_asked_time_and_says_only_how_long() {
        let waits = run(slots(1), 167, 180);
        let started = Instant::now();
        assert_eq!(waits.wait(30).await, json!({"waited_seconds": 30}));
        assert_eq!(started.elapsed(), Duration::from_secs(30));
        assert_eq!(waits.slots.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_background_command_ends_a_wait_early() {
        let waits = run(slots(1), 167, 180);
        let started = Instant::now();
        let wake = tokio::time::sleep(Duration::from_secs(7));
        let result = waits.wait_or(30, wake).await;
        assert_eq!(
            result,
            json!({"waited_seconds": 7, "woken_by": "background_command_finished"})
        );
        assert_eq!(started.elapsed(), Duration::from_secs(7));
        // The whole wait stays charged, so waking adds no waiting time.
        assert_eq!(waits.used.lock().unwrap().1, Duration::from_secs(30));
        assert_eq!(waits.slots.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_wait_never_waits_for_the_wake() {
        let waits = run(slots(1), 20, 180);
        let started = Instant::now();
        let result = waits.wait_or(30, std::future::pending()).await;
        assert_eq!(result["refused"], "too_close_to_time_limit");
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn refuses_without_delay_outside_one_to_sixty_seconds() {
        let waits = run(slots(1), 467, 480);
        let started = Instant::now();
        for seconds in [0, 61, u64::MAX] {
            assert_eq!(
                waits.wait(seconds).await,
                json!({"waited_seconds": 0, "refused": "invalid_seconds"})
            );
        }
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(waits.wait(60).await, json!({"waited_seconds": 60}));
    }

    #[tokio::test(start_paused = true)]
    async fn refuses_a_wait_that_would_leave_under_ten_seconds() {
        let waits = run(slots(1), 40, 180);
        let started = Instant::now();
        assert_eq!(
            waits.wait(31).await,
            json!({"waited_seconds": 0, "refused": "too_close_to_time_limit"})
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(waits.wait(30).await, json!({"waited_seconds": 30}));
        // Ten seconds remain: nothing more fits.
        assert_eq!(
            waits.wait(1).await,
            json!({"waited_seconds": 0, "refused": "too_close_to_time_limit"})
        );
    }

    #[tokio::test(start_paused = true)]
    async fn total_waiting_stops_at_half_the_time_limit() {
        // A 60 second run may wait 30 seconds in total.
        let waits = run(slots(1), 600, 60);
        assert_eq!(waits.wait(20).await, json!({"waited_seconds": 20}));
        assert_eq!(
            waits.wait(11).await,
            json!({"waited_seconds": 0, "refused": "waiting_budget_spent"})
        );
        assert_eq!(waits.wait(10).await, json!({"waited_seconds": 10}));
        assert_eq!(
            waits.wait(1).await,
            json!({"waited_seconds": 0, "refused": "waiting_budget_spent"})
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_gets_five_waits() {
        let waits = run(slots(1), 600, 480);
        for _ in 0..MAX_WAITS {
            assert_eq!(waits.wait(1).await, json!({"waited_seconds": 1}));
        }
        assert_eq!(
            waits.wait(1).await,
            json!({"waited_seconds": 0, "refused": "wait_limit_reached"})
        );
    }

    #[tokio::test(start_paused = true)]
    async fn four_runs_wait_at_once_and_a_fifth_is_refused() {
        let slots = slots(RUNS);
        let mut waiting = Vec::new();
        for _ in 0..RUNS {
            let waits = run(slots, 600, 480);
            waiting.push(tokio::spawn(async move { waits.wait(60).await }));
        }
        tokio::task::yield_now().await;
        assert_eq!(slots.available_permits(), 0);
        let fifth = run(slots, 600, 480);
        let started = Instant::now();
        assert_eq!(
            fifth.wait(5).await,
            json!({"waited_seconds": 0, "refused": "too_many_runs_waiting"})
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
        // A refusal for a full house costs the run nothing.
        assert_eq!(*fifth.used.lock().unwrap(), (0, Duration::ZERO));
        for wait in waiting {
            assert_eq!(wait.await.unwrap(), json!({"waited_seconds": 60}));
        }
        assert_eq!(fifth.wait(5).await, json!({"waited_seconds": 5}));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stopped_run_ends_its_wait_at_once() {
        let slots = slots(1);
        let waits = Arc::new(run(slots, 600, 480));
        let task = {
            let waits = waits.clone();
            tokio::spawn(async move { waits.wait(60).await })
        };
        tokio::task::yield_now().await;
        assert_eq!(slots.available_permits(), 0);
        let started = Instant::now();
        // A stop, a lost lease and the run's cutoff all drop the future.
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(slots.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_run_cutoff_cuts_a_wait_short() {
        let waits = run(slots(1), 600, 480);
        let started = Instant::now();
        let cut = tokio::time::timeout(Duration::from_secs(5), waits.wait(60)).await;
        assert!(cut.is_err());
        assert_eq!(started.elapsed(), Duration::from_secs(5));
        assert_eq!(waits.slots.available_permits(), 1);
    }
}
