//! What happens to a read attempt that ended in an error: another attempt, a
//! short notice through the normal delivery path, or silence.
//!
//! A denied or unverifiable requester, and a run whose lease or scope is
//! gone, is never retried here and never receives a notice. Everyone else
//! hears back once: either the answer of a later attempt or one fixed notice
//! with the run reference. A notice passes the same checks as an answer.
use super::*;
use crate::providers::retry::Temporary;
use std::sync::atomic::Ordering;

/// A provider's Retry-After is honoured up to this long. A longer wait is
/// reported to the requester instead.
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// Another attempt must start within this long after the request arrived,
/// the same horizon one attempt gets. Later failures are reported.
const WINDOW: Duration = Duration::from_secs(8 * 60);
/// The checks before a notice get their own short deadline.
const CHECK: Duration = Duration::from_secs(10);
/// A read that used its whole time budget has almost no lease left. The
/// checks and the staging of its notice may hold the run this long past the
/// attempt's deadline, never past the run's expiry.
const GRACE: Duration = Duration::from_secs(15);
/// Exhausted runs reported per sweep.
const SWEEP: usize = 10;

const TEMPORARY: &str = "I couldn't finish this request because of a temporary problem.";
const TIMED_OUT: &str = "I ran out of time before I could finish this request.";
const FAILED: &str = "I couldn't finish this request.";
const EXHAUSTED: &str = "I couldn't finish this request after several attempts.";
/// What the requester can do next. After a tool ran, or when earlier
/// attempts are unknown, asking again could repeat a step.
const AGAIN: &str = "Please try again in a moment.";
const CHECK_FIRST: &str = "Some steps may already have run, so please check before asking again.";
const ADMIN: &str = "Please share the reference with an admin.";

/// Marks an error from the Slack audience check. Such a requester could not
/// be verified, whatever the underlying cause was.
#[derive(Debug)]
pub(super) struct Unverified;

impl std::fmt::Display for Unverified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unverified audience")
    }
}

/// A provider failed before any tool ran, so the whole attempt can be
/// repeated. It carries the notice the requester gets if it is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unavailable {
    reason: &'static str,
    text: &'static str,
    after: Duration,
}

impl Unavailable {
    pub(super) fn new(reason: &'static str, text: &'static str, after: Duration) -> Self {
        Self {
            reason,
            text,
            after,
        }
    }

    pub(super) fn gap(gap: Gap, after: Duration) -> Self {
        let (reason, text) = gap.description();
        Self::new(reason, text, after)
    }
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("provider temporarily unavailable")
    }
}

impl std::error::Error for Unavailable {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Refused or unverifiable access, or a lost lease or scope. Silent.
    Denied,
    /// A failure that may pass. Repeated only while no tool has run. An
    /// investigation brings its own notice text.
    Transient {
        after: Duration,
        text: Option<&'static str>,
    },
    /// The attempt used its whole time budget. Reported, not repeated.
    Timeout,
    /// Anything else. Reported, not repeated.
    Failed,
    /// Every attempt ended without a worker finishing it.
    Exhausted,
}

impl Class {
    /// The fixed notice for this class. `acted` is whether a tool ran.
    fn notice(self, acted: bool) -> String {
        let (what, next) = match self {
            Self::Transient { .. } if acted => (TEMPORARY, CHECK_FIRST),
            Self::Transient { .. } => (TEMPORARY, AGAIN),
            Self::Timeout if acted => (TIMED_OUT, CHECK_FIRST),
            Self::Timeout => (TIMED_OUT, AGAIN),
            Self::Exhausted => (EXHAUSTED, CHECK_FIRST),
            Self::Denied | Self::Failed => (FAILED, ADMIN),
        };
        format!("{what} {next}")
    }
}

/// Runs a person is waiting on in a thread. A watch poll repeats on its own
/// schedule. Buttons, approvals and resumed runs keep their own receipts and
/// fences, so they are left as they were.
fn covered(job: &Job) -> bool {
    job.watch_parent.is_none()
        && job.edit_of.is_none()
        && job.mcp_ticket.is_none()
        && !job.ts.starts_with("button:")
        && crate::actions::decision(job).is_none()
}

/// Whether the queue may run this attempt again from the start.
pub(super) fn repeatable(job: &Job) -> bool {
    covered(job) && !job.acted.load(Ordering::Acquire)
}

/// A failure that is known to be temporary, with its stable log reason and
/// the provider's requested wait. Only positively identified errors count:
/// provider timeouts, rate limits and 5xx responses, connection failures,
/// and a database that was briefly unreachable or reported a conflict.
pub(super) fn transient(e: &anyhow::Error) -> Option<(&'static str, Duration)> {
    if let Some(Temporary(after)) = e.downcast_ref::<Temporary>() {
        return Some((crate::diag::classify(e).0.label(), *after));
    }
    for cause in e.chain() {
        if let Some(db) = cause.downcast_ref::<sqlx::Error>() {
            let reason = telemetry::database(db).0;
            return matches!(
                reason,
                "database_pool_timeout" | "database_unreachable" | "database_conflict"
            )
            .then_some((reason, Duration::ZERO));
        }
        if let Some(http) = cause.downcast_ref::<reqwest::Error>() {
            let status = http.status().map(|s| u64::from(s.as_u16()));
            return if http.is_timeout() {
                Some(("http_timeout", Duration::ZERO))
            } else if http.is_connect() {
                Some(("http_connect", Duration::ZERO))
            } else if status.is_some_and(crate::providers::retry::status) {
                Some(("http_status", Duration::ZERO))
            } else {
                None
            };
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind::*;
            return matches!(
                io.kind(),
                ConnectionReset
                    | ConnectionAborted
                    | ConnectionRefused
                    | BrokenPipe
                    | TimedOut
                    | UnexpectedEof
            )
            .then_some(("io", Duration::ZERO));
        }
    }
    None
}

/// The class of a failed read and its stable log reason. Denials are checked
/// first, so a temporary cause underneath one is never retried.
fn classify(e: &anyhow::Error, c: &telemetry::Cause) -> (Class, &'static str) {
    match c.detail {
        Some("access denied") => return (Class::Denied, "policy_denied"),
        Some("job authorization lost") => return (Class::Denied, "authorization_lost"),
        Some("unverified audience") => return (Class::Denied, "audience_unverified"),
        Some("job lease lost" | "read lease or scope lost") => {
            return (Class::Denied, "lease_or_scope_lost");
        }
        _ => {}
    }
    if e.downcast_ref::<Unverified>().is_some() {
        return (Class::Denied, "audience_unverified");
    }
    // A missing row means the lease, the channel scope or the thread changed.
    if e.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<sqlx::Error>(),
            Some(sqlx::Error::RowNotFound)
        )
    }) {
        return (Class::Denied, c.reason);
    }
    if let Some(u) = e.downcast_ref::<Unavailable>() {
        return (
            Class::Transient {
                after: u.after,
                text: Some(u.text),
            },
            u.reason,
        );
    }
    if e.is::<tokio::time::error::Elapsed>() {
        return (Class::Timeout, "read_timeout");
    }
    if let Some((reason, after)) = transient(e) {
        return (Class::Transient { after, text: None }, reason);
    }
    if c.reason == "timeout" {
        return (Class::Timeout, c.reason);
    }
    (Class::Failed, c.reason)
}

/// Time since the request arrived, including earlier attempts and waits.
fn age(job: &Job) -> Duration {
    Duration::from_millis(u64::try_from(job.claim_ms).unwrap_or(0))
        + job.claimed.map(|t| t.elapsed()).unwrap_or_default()
}

/// The wait before another attempt: the queue's exponential step or the
/// provider's Retry-After, whichever is longer, plus up to a quarter of the
/// step so that runs which failed together do not return together. `None`
/// when claims are used up, the provider asks for too long a wait, or the
/// attempt would start outside the window.
fn backoff(attempts: i32, after: Duration, age: Duration, jitter: u8) -> Option<Duration> {
    if attempts >= queue::MAX_ATTEMPTS || after > LONGEST_WAIT {
        return None;
    }
    let step = Duration::from_secs(1 << attempts.clamp(0, 5));
    let delay = step.max(after) + step * u32::from(jitter) / 1024;
    (age + delay <= WINDOW).then_some(delay)
}

/// Stage one fixed notice for a requester who still passes every check an
/// answer needs. It is delivered by the send stage like any reply, carries
/// the run reference and is never learnable. Returns false when the
/// requester could not be verified, so the caller stays silent.
async fn report(
    app: &App,
    job: &Job,
    class: Class,
    reason: &'static str,
    c: &telemetry::Cause,
    started: std::time::Instant,
) -> Result<bool> {
    let ops = [
        Operation::History,
        Operation::Discover,
        Operation::ModelInput,
        Operation::Deliver,
    ];
    let mut held = job.clone();
    held.deadline = job.deadline.max(chrono::Utc::now() + GRACE);
    let verified = queue::guard(app, &held, timeout(CHECK, authorized(app, job, &ops))).await?;
    if job.audience.limited() {
        queue::audience_limited(app, job).await?;
        return Ok(true);
    }
    if !matches!(verified, Ok(Ok(()))) {
        return Ok(false);
    }
    let text = match class {
        // The investigation's own wording and event, as before a retry existed.
        Class::Transient {
            text: Some(text), ..
        } => failure_reply(job, reason, text.into()),
        _ => format!(
            "{}\nReference: {}",
            class.notice(job.acted.load(Ordering::Acquire)),
            telemetry::reference(job.id)
        ),
    };
    // The notice must not turn the checklist into a success.
    let _ = crate::plan::failed(app, job).await;
    queue::complete_turn(app, job, &text, false).await?;
    tracing::warn!(
        event = "run.read",
        outcome = "failed",
        reason,
        cause = c.detail,
        code = c.code.as_deref(),
        chars = text.chars().count(),
        elapsed_ms = telemetry::ms(started.elapsed()),
        "run failed, notice ready for delivery"
    );
    Ok(true)
}

async fn silence(
    app: &App,
    job: &Job,
    reason: &'static str,
    c: &telemetry::Cause,
    started: std::time::Instant,
) -> Result<()> {
    let _ = crate::plan::stopped(app, job).await;
    queue::cancel(app, job).await?;
    tracing::warn!(
        event = "run.read",
        outcome = "cancelled",
        reason,
        cause = c.detail,
        code = c.code.as_deref(),
        "run cancelled without a reply"
    );
    finish("cancelled", reason, started);
    Ok(())
}

/// Settle a read that returned an error while this worker still holds it.
pub(super) async fn recover(
    app: &App,
    job: &Job,
    e: anyhow::Error,
    started: std::time::Instant,
) -> Result<()> {
    let c = telemetry::cause(&e);
    let (class, reason) = classify(&e, &c);
    if class == Class::Denied || !covered(job) {
        return silence(app, job, reason, &c, started).await;
    }
    if let Class::Transient { after, .. } = class
        && !job.acted.load(Ordering::Acquire)
        && let Some(delay) = backoff(job.attempts, after, age(job), rand::random())
        && queue::retry_read(app, job, delay).await?
    {
        // The receipt reaction and the plan stay: the run is still pending.
        tracing::info!(
            event = "queue.retry",
            outcome = "scheduled",
            reason,
            cause = c.detail,
            code = c.code.as_deref(),
            delay_ms = telemetry::ms(delay),
            elapsed_ms = telemetry::ms(started.elapsed()),
            "read scheduled for another attempt"
        );
        return Ok(());
    }
    if !quiet(job) && report(app, job, class, reason, &c, started).await? {
        return Ok(());
    }
    silence(app, job, reason, &c, started).await
}

/// Tell the requesters of reads whose attempts ran out while no worker held
/// them, for example after repeated restarts. Each run is taken once.
pub async fn report_exhausted(app: &App) {
    for _ in 0..SWEEP {
        let job = match queue::claim_exhausted(app).await {
            Ok(Some(job)) => job,
            Ok(None) => return,
            Err(e) => {
                if let Some(suppressed) = telemetry::NOISE.allow("queue.exhausted") {
                    let c = telemetry::cause(&e);
                    tracing::warn!(
                        event = "queue.claim",
                        outcome = "failed",
                        reason = c.reason,
                        cause = c.detail,
                        code = c.code.as_deref(),
                        suppressed,
                        "could not look for exhausted runs"
                    );
                }
                return;
            }
        };
        telemetry::NOISE.reset("queue.exhausted");
        let span = telemetry::run_span(&job);
        async {
            let started = std::time::Instant::now();
            let c = telemetry::Cause::default();
            let reason = "attempts_exhausted";
            let result = async {
                let mut scoped = app.clone();
                scoped.tools = job_catalog(app, &job).await?;
                if !report(&scoped, &job, Class::Exhausted, reason, &c, started).await? {
                    silence(&scoped, &job, reason, &c, started).await?;
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(e) = result {
                let c = telemetry::cause(&e);
                tracing::warn!(
                    event = "run.interrupted",
                    outcome = "lease_lost",
                    reason = c.reason,
                    cause = c.detail,
                    code = c.code.as_deref(),
                    "exhausted run could not be reported, it will expire"
                );
            }
        }
        .instrument(span)
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(e: anyhow::Error) -> (Class, &'static str) {
        classify(&e, &telemetry::cause(&e))
    }

    fn transient_with(after: u64) -> Class {
        Class::Transient {
            after: Duration::from_secs(after),
            text: None,
        }
    }

    #[test]
    fn only_identified_temporary_failures_are_transient() {
        use crate::diag::{Class as Kind, Fault};
        let limited = anyhow::Error::from(Temporary(Duration::from_secs(7)))
            .context(Fault::new(Kind::RateLimited, "temporary provider failure").status(429));
        assert_eq!(class(limited), (transient_with(7), "rate_limited"));
        assert_eq!(
            class(crate::providers::retry::temporary()),
            (transient_with(0), "upstream_unavailable")
        );
        assert_eq!(
            class(sqlx::Error::PoolTimedOut.into()),
            (transient_with(0), "database_pool_timeout")
        );
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert_eq!(
            class(anyhow::Error::from(reset).context("reading the thread")),
            (transient_with(0), "io")
        );
        let model = Unavailable::gap(Gap::Upstream, Duration::from_secs(3));
        assert_eq!(
            class(model.into()),
            (
                Class::Transient {
                    after: Duration::from_secs(3),
                    text: Some(Gap::Upstream.description().1),
                },
                "upstream_unavailable"
            )
        );
        // Unknown failures are reported, never repeated.
        assert_eq!(
            class(anyhow::anyhow!("invalid proposal")),
            (Class::Failed, "error")
        );
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(class(denied.into()), (Class::Failed, "io"));
        assert_eq!(
            class(sqlx::Error::PoolClosed.into()),
            (Class::Failed, "database_pool_closed")
        );
    }

    #[tokio::test]
    async fn the_time_budget_is_reported_not_repeated() {
        let elapsed = timeout(Duration::ZERO, std::future::pending::<()>())
            .await
            .unwrap_err();
        assert_eq!(
            class(anyhow::Error::from(elapsed)),
            (Class::Timeout, "read_timeout")
        );
    }

    // A temporary cause underneath a denial or a lost scope changes nothing.
    #[test]
    fn denials_and_lost_scope_stay_silent_whatever_caused_them() {
        let temporary = crate::providers::retry::temporary;
        for (error, reason) in [
            (anyhow::anyhow!("access denied"), "policy_denied"),
            (
                temporary().context("job authorization lost"),
                "authorization_lost",
            ),
            (temporary().context(Unverified), "audience_unverified"),
            (
                temporary()
                    .context(Unverified)
                    .context("job authorization lost"),
                "authorization_lost",
            ),
            (
                anyhow::anyhow!("unverified audience"),
                "audience_unverified",
            ),
            (
                anyhow::Error::from(sqlx::Error::PoolTimedOut).context(Unverified),
                "audience_unverified",
            ),
            (sqlx::Error::RowNotFound.into(), "database_row_missing"),
            (
                anyhow::anyhow!("read lease or scope lost"),
                "lease_or_scope_lost",
            ),
            (anyhow::anyhow!("job lease lost"), "lease_or_scope_lost"),
        ] {
            assert_eq!(class(error), (Class::Denied, reason));
        }
    }

    #[test]
    fn a_notice_never_invites_a_blind_repeat_after_tool_activity() {
        let temporary = transient_with(0);
        assert!(temporary.notice(false).ends_with(AGAIN));
        assert!(Class::Timeout.notice(false).ends_with(AGAIN));
        for class in [temporary, Class::Timeout] {
            assert!(class.notice(true).ends_with(CHECK_FIRST));
        }
        // Earlier attempts of an exhausted run are unknown.
        for acted in [false, true] {
            assert!(Class::Exhausted.notice(acted).ends_with(CHECK_FIRST));
            assert!(Class::Failed.notice(acted).ends_with(ADMIN));
        }
    }

    #[test]
    fn backoff_grows_honours_retry_after_and_stays_bounded() {
        let none = Duration::ZERO;
        let secs = Duration::from_secs;
        // The same steps the queue uses for a released delivery, plus jitter.
        assert_eq!(backoff(1, none, none, 0), Some(secs(2)));
        assert_eq!(backoff(2, none, none, 0), Some(secs(4)));
        assert_eq!(backoff(4, none, none, 0), Some(secs(16)));
        let jittered = backoff(3, none, none, 255).unwrap();
        assert!(jittered > secs(8) && jittered < secs(10));
        // Retry-After wins when it is longer, up to the longest wait.
        assert_eq!(backoff(1, secs(30), none, 0), Some(secs(30)));
        assert_eq!(backoff(1, secs(1), none, 0), Some(secs(2)));
        assert_eq!(backoff(1, LONGEST_WAIT, none, 0), Some(LONGEST_WAIT));
        assert_eq!(backoff(1, LONGEST_WAIT + secs(1), none, 0), None);
        // No claim is left after the last attempt.
        assert_eq!(backoff(queue::MAX_ATTEMPTS, none, none, 0), None);
        // The next attempt must start inside the window.
        assert_eq!(backoff(1, none, WINDOW - secs(2), 0), Some(secs(2)));
        assert_eq!(backoff(1, none, WINDOW - secs(1), 0), None);
    }

    #[test]
    fn only_plain_requests_without_tool_activity_are_repeated() {
        let mut job = crate::fixtures::job("100.000001");
        job.stage = Stage::Read;
        assert!(repeatable(&job));
        // A run resumed after a sign-in or a choice works on a copy of the
        // job without its ticket. The copy shares the mark.
        let mut copy = job.clone();
        copy.mcp_ticket = None;
        job.acted.store(true, Ordering::Release);
        assert!(covered(&job) && !repeatable(&job) && !repeatable(&copy));
        let plain = || {
            let mut job = crate::fixtures::job("100.000001");
            job.stage = Stage::Read;
            job
        };
        let mut watch = plain();
        watch.watch_parent = Some(uuid::Uuid::new_v4());
        let mut button = plain();
        button.ts = "button:regen:1".into();
        let mut resumed = plain();
        resumed.mcp_ticket = Some(uuid::Uuid::new_v4());
        let mut approval = plain();
        approval.text = format!("confirm {}", uuid::Uuid::new_v4());
        let mut edit = plain();
        edit.edit_of = Some(uuid::Uuid::new_v4());
        for job in [watch, button, resumed, approval, edit] {
            assert!(!covered(&job) && !repeatable(&job));
        }
    }
}
