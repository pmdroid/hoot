//! Durable admission, status, steering and stop for background Implementer
//! jobs, kept in PostgreSQL.
//!
//! A start admits at most one active job per thread and deduplicates by the
//! turn that asked for it, even after the job finished, so a replayed Slack
//! event never starts a second job. Admission is one transaction under a
//! per-installation lock, with a unique index behind it. Each job stores its
//! absolute deadline and its tool-call and spend limits once; a retry keeps
//! them and what was already used.
//!
//! Status, steering and stop are controls on one exact job. Each is bound to
//! the job id, the original requester and the thread, and refused with a
//! fixed [`Refusal`] otherwise. Controls never go through admission, so they
//! work while the queue is full, and they never touch the chat queue or a VM.
//! A control on a job that already finished cannot reach a later job in the
//! same thread.
//!
//! Steering is text only. It is queued in order, deduplicated by Slack event
//! id, and taken by the worker exactly once before its next model turn. At
//! completion, [`finish`] either hands back directions that still have to be
//! applied, so the job goes on, or marks them too late for the caller to say
//! so. Nothing in a direction can change the model, the target, permissions or
//! approval: there is no field for any of them.
//!
//! Stop changes the stored state at once, clears the lease so a worker in any
//! process loses it on its next renewal, and signals a worker in this process
//! through [`Lease::stopped`]. On startup, [`reconcile`] marks jobs whose lease
//! expired while they worked as interrupted. They are never run again, so no
//! write or post repeats. Queued jobs stay queued.
#![allow(
    dead_code,
    reason = "retry, the blocked activity and some status fields wait for approvals and repository jobs"
)]

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use tokio::sync::watch;
use uuid::Uuid;

use super::model::Pinned;
use crate::App;

/// The longest direction the requester can send, in bytes.
pub(crate) const MAX_DIRECTION_BYTES: usize = 4_000;
/// The longest task a job can be started with, in bytes.
pub(crate) const MAX_TASK_BYTES: usize = 16_000;
/// The longest progress note a worker can store, in bytes.
pub(crate) const MAX_NOTE_BYTES: usize = 500;
/// The longest model id a job can pin, in bytes.
const MAX_MODEL_BYTES: usize = 200;
/// The longest a job may run, from admission.
pub(crate) const MAX_RUN_TIME: Duration = Duration::from_secs(24 * 60 * 60);
/// How many jobs may be queued or running at once per installation.
pub(crate) const DEFAULT_CAPACITY: i64 = 4;

/// Where a job stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Queued,
    Working,
    /// Running, but waiting on something outside the job, such as approval.
    Blocked,
    Succeeded,
    Failed,
    /// Stopped by its requester.
    Stopped,
    /// Its deadline passed.
    Expired,
    /// Its lease ran out while it worked, for example across a restart. It is
    /// never run again.
    Interrupted,
}

impl State {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Expired => "expired",
            Self::Interrupted => "interrupted",
        }
    }

    pub(crate) fn is_final(self) -> bool {
        !matches!(self, Self::Queued | Self::Working | Self::Blocked)
    }
}

impl TryFrom<String> for State {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Ok(match value.as_str() {
            "queued" => Self::Queued,
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "stopped" => Self::Stopped,
            "expired" => Self::Expired,
            "interrupted" => Self::Interrupted,
            _ => return Err(format!("unknown implementer job state {value:?}")),
        })
    }
}

/// How the worker ends a job. Only the requester stops one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    Succeeded,
    Failed,
    /// The worker reached the job's deadline.
    Expired,
}

impl Outcome {
    fn state(self) -> State {
        match self {
            Self::Succeeded => State::Succeeded,
            Self::Failed => State::Failed,
            Self::Expired => State::Expired,
        }
    }
}

/// What a running job is doing, as the worker reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Activity {
    Working,
    Blocked,
}

/// Why a start or a control was refused. `reason` is a fixed word, safe to
/// log and to show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
    /// A field is empty, too long or out of range.
    InvalidRequest,
    /// The installation already runs as many jobs as it may.
    QueueFull,
    /// No such job in this installation.
    UnknownJob,
    /// The job belongs to another channel or thread.
    WrongThread,
    /// Only the person who started the job controls it.
    NotRequester,
    /// The job already finished.
    Finished,
    EmptyDirection,
    DirectionTooLong,
    /// The worker's lease no longer holds.
    LeaseLost,
    DeadlinePassed,
    ToolCallLimit,
}

impl Refusal {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::QueueFull => "queue_full",
            Self::UnknownJob => "unknown_job",
            Self::WrongThread => "wrong_thread",
            Self::NotRequester => "not_requester",
            Self::Finished => "job_finished",
            Self::EmptyDirection => "direction_empty",
            Self::DirectionTooLong => "direction_too_long",
            Self::LeaseLost => "lease_lost",
            Self::DeadlinePassed => "deadline_passed",
            Self::ToolCallLimit => "tool_call_limit",
        }
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Refused(Refusal),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

impl From<Refusal> for Error {
    fn from(r: Refusal) -> Self {
        Self::Refused(r)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(r) => write!(f, "implementer job refused: {}", r.reason()),
            Self::Db(_) => f.write_str("implementer job store unavailable"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Refused(_) => None,
            Self::Db(e) => Some(e),
        }
    }
}

/// What a job may use. Stored at admission and never reset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Limits {
    pub tool_calls: i32,
    pub spend_micros: i64,
    /// From admission to the absolute deadline.
    pub run_time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            tool_calls: i32::MAX,
            spend_micros: i64::MAX,
            run_time: Duration::from_secs(2 * 60 * 60),
        }
    }
}

/// What a job runs under, fixed at admission: the pinned model and the
/// channel's scope and sandbox revisions the chat turn was offered the
/// Implementer under. A job without one is never dispatched.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Grant<'a> {
    pub pin: &'a Pinned,
    pub scope_revision: i64,
    pub sandbox_revision: i64,
}

/// A request to start a job, from the turn `origin` in the thread `root`.
#[derive(Clone, Debug)]
pub(crate) struct Start<'a> {
    pub channel: &'a str,
    pub root: &'a str,
    pub actor: &'a str,
    /// The Slack event or message id of the turn that asked for the job.
    pub origin: &'a str,
    /// The model id the job is pinned to.
    pub model: &'a str,
    pub task: &'a str,
    pub limits: Limits,
    /// `None` only in tests of admission alone.
    pub grant: Option<Grant<'a>>,
}

/// A status, steer or stop request for one job.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Control<'a> {
    pub job: Uuid,
    pub channel: &'a str,
    pub root: &'a str,
    pub actor: &'a str,
}

/// A job as stored. Read without touching any VM.
#[derive(Clone, Debug, sqlx::FromRow)]
pub(crate) struct Status {
    pub id: Uuid,
    #[sqlx(try_from = "String")]
    pub state: State,
    pub channel: String,
    pub root: String,
    pub actor: String,
    pub model: String,
    pub note: String,
    pub progress_ts: Option<String>,
    pub deadline: DateTime<Utc>,
    pub tool_calls: i32,
    pub max_tool_calls: i32,
    pub spend_micros: i64,
    pub max_spend_micros: i64,
    pub attempts: i32,
    /// Directions queued but not yet taken by the worker.
    pub pending: i64,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// What a start did.
#[derive(Clone, Debug)]
pub(crate) enum Started {
    /// A new job was queued.
    Admitted(Status),
    /// This turn already started a job. Its current status, final or not.
    Duplicate(Status),
    /// The thread already has an active job.
    Busy(Status),
}

impl Started {
    pub(crate) fn status(&self) -> &Status {
        match self {
            Self::Admitted(s) | Self::Duplicate(s) | Self::Busy(s) => s,
        }
    }
}

/// The admission decision, without I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Admit {
    New,
    Duplicate,
    Busy,
}

/// A direction from the requester.
#[derive(Clone, Debug, Eq, PartialEq, sqlx::FromRow)]
pub(crate) struct Direction {
    pub seq: i64,
    pub event_id: String,
    pub actor: String,
    pub text: String,
}

/// Where a direction stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectionState {
    Pending,
    Applied,
    TooLate,
}

impl TryFrom<String> for DirectionState {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Ok(match value.as_str() {
            "pending" => Self::Pending,
            "applied" => Self::Applied,
            "too_late" => Self::TooLate,
            _ => return Err(format!("unknown direction state {value:?}")),
        })
    }
}

/// The acknowledgement of a steer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Ack {
    pub job: Uuid,
    pub seq: i64,
    pub state: DirectionState,
    /// This event was already queued; nothing new was added.
    pub duplicate: bool,
    /// Pending directions up to and including this one.
    pub position: i64,
}

/// What a job has used.
#[derive(Clone, Copy, Debug, Eq, PartialEq, sqlx::FromRow)]
pub(crate) struct Usage {
    pub tool_calls: i32,
    pub max_tool_calls: i32,
    pub spend_micros: i64,
    pub max_spend_micros: i64,
}

impl Usage {
    pub(crate) fn spend_left(&self) -> bool {
        self.spend_micros < self.max_spend_micros
    }

    pub(crate) fn calls_left(&self) -> bool {
        self.tool_calls < self.max_tool_calls
    }
}

/// What [`finish`] did.
#[derive(Clone, Debug)]
pub(crate) enum Finished {
    /// Directions arrived that the job must still apply. They are taken, and
    /// the job keeps working.
    Continue(Vec<Direction>),
    /// The job is final. Directions that were still pending are too late.
    Closed {
        status: Box<Status>,
        too_late: Vec<Direction>,
    },
}

/// The settlement decision at completion, without I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Settle {
    Continue,
    Close,
}

/// What [`reconcile`] changed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Reconciled {
    pub interrupted: u64,
    pub expired: u64,
}

/// A worker's claim on a job. Dropping it forgets its stop signal.
#[derive(Debug)]
pub(crate) struct Lease {
    pub id: Uuid,
    pub token: Uuid,
    pub channel: String,
    pub root: String,
    pub actor: String,
    pub model: String,
    pub task: String,
    pub deadline: DateTime<Utc>,
    pub attempts: i32,
    /// The model pinned at admission. `None` for a job admitted without one,
    /// which the run loop never dispatches.
    pub pin: Option<Pinned>,
    pub scope_revision: Option<i64>,
    pub sandbox_revision: Option<i64>,
    /// The Slack message that shows the job's progress, if posted.
    pub progress_ts: Option<String>,
    stopped: watch::Receiver<bool>,
}

/// A claimed row, before its stop signal is attached.
#[derive(sqlx::FromRow)]
struct Claimed {
    id: Uuid,
    channel: String,
    root: String,
    actor: String,
    model: String,
    task: String,
    deadline: DateTime<Utc>,
    attempts: i32,
    model_pin: Option<serde_json::Value>,
    scope_revision: Option<i64>,
    sandbox_revision: Option<i64>,
    progress_ts: Option<String>,
}

impl Lease {
    /// Becomes true when the requester stops the job in this process. A stop
    /// in another process shows as a failed [`renew`].
    pub(crate) fn stopped(&self) -> watch::Receiver<bool> {
        self.stopped.clone()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut signals = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        if signals.get(&self.id).is_some_and(|(t, _)| *t == self.token) {
            signals.remove(&self.id);
        }
    }
}

/// Stop signals for jobs leased in this process, by job id and lease token.
type Signals = HashMap<Uuid, (Uuid, watch::Sender<bool>)>;
static SIGNALS: LazyLock<Mutex<Signals>> = LazyLock::new(Default::default);

fn subscribe(job: Uuid, token: Uuid) -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    SIGNALS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(job, (token, tx));
    rx
}

fn signal(job: Uuid) {
    if let Some((_, tx)) = SIGNALS.lock().unwrap_or_else(|e| e.into_inner()).get(&job) {
        tx.send_replace(true);
    }
}

fn too_long(value: &str, max: usize) -> bool {
    value.len() > max
}

fn blank(value: &str) -> bool {
    value.trim().is_empty()
}

/// Whether a start is well formed. `bot` is Hoot's own user id.
pub(crate) fn validate(start: &Start<'_>, bot: &str) -> Result<(), Refusal> {
    let limits = start.limits;
    let bad = !start.channel.starts_with('C')
        || blank(start.root)
        || blank(start.actor)
        || start.actor == bot
        || blank(start.origin)
        || blank(start.model)
        || too_long(start.model, MAX_MODEL_BYTES)
        || blank(start.task)
        || too_long(start.task, MAX_TASK_BYTES)
        || limits.tool_calls <= 0
        || limits.spend_micros <= 0
        || limits.run_time.is_zero()
        || limits.run_time > MAX_RUN_TIME
        || start
            .grant
            .is_some_and(|grant| grant.pin.model != start.model);
    if bad {
        Err(Refusal::InvalidRequest)
    } else {
        Ok(())
    }
}

/// The admission rule. `origin` is the job this turn already started, if any,
/// `thread` the thread's active job, and `active` the installation's count of
/// queued and running jobs.
pub(crate) fn admit(
    start: &Start<'_>,
    bot: &str,
    origin: Option<&Status>,
    thread: Option<&Status>,
    active: i64,
    capacity: i64,
) -> Result<Admit, Refusal> {
    validate(start, bot)?;
    if let Some(job) = origin {
        // A replay of the same turn sees the job it started, and nobody else's.
        if job.channel != start.channel || job.root != start.root {
            return Err(Refusal::WrongThread);
        }
        if job.actor != start.actor {
            return Err(Refusal::NotRequester);
        }
        return Ok(Admit::Duplicate);
    }
    if thread.is_some() {
        return Ok(Admit::Busy);
    }
    if active >= capacity {
        return Err(Refusal::QueueFull);
    }
    Ok(Admit::New)
}

/// Whether `control` may act on `job`. Steer and stop need an unfinished job;
/// status works on any.
pub(crate) fn bind(
    job: Option<&Status>,
    control: &Control<'_>,
    unfinished: bool,
) -> Result<(), Refusal> {
    let Some(job) = job.filter(|j| j.id == control.job) else {
        return Err(Refusal::UnknownJob);
    };
    if job.channel != control.channel || job.root != control.root {
        return Err(Refusal::WrongThread);
    }
    if job.actor != control.actor {
        return Err(Refusal::NotRequester);
    }
    if unfinished && job.state.is_final() {
        return Err(Refusal::Finished);
    }
    Ok(())
}

/// A direction's text, trimmed, or why it is refused.
pub(crate) fn direction(text: &str) -> Result<&str, Refusal> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Refusal::EmptyDirection);
    }
    if too_long(text, MAX_DIRECTION_BYTES) {
        return Err(Refusal::DirectionTooLong);
    }
    Ok(text)
}

/// The rule at completion. A successful job with time and budget left goes
/// on to apply directions that arrived; anything else closes, and those
/// directions are too late.
pub(crate) fn settle(outcome: Outcome, pending: bool, budget_left: bool) -> Settle {
    if pending && outcome == Outcome::Succeeded && budget_left {
        Settle::Continue
    } else {
        Settle::Close
    }
}

/// What a worker's claim must still hold.
#[derive(Clone, Debug, sqlx::FromRow)]
struct Held {
    #[sqlx(try_from = "String")]
    state: State,
    token: Option<Uuid>,
    leased: bool,
    in_time: bool,
    tool_calls: i32,
    max_tool_calls: i32,
    spend_micros: i64,
    max_spend_micros: i64,
}

impl Held {
    /// The lease rule: a finished job, another token or an expired lease.
    fn check(&self, token: Uuid, live: bool) -> Result<(), Refusal> {
        if self.state.is_final() {
            return Err(Refusal::Finished);
        }
        if self.token != Some(token) || (live && !self.leased) {
            return Err(Refusal::LeaseLost);
        }
        Ok(())
    }

    fn budget_left(&self) -> bool {
        self.in_time
            && self.tool_calls < self.max_tool_calls
            && self.spend_micros < self.max_spend_micros
    }
}

const STATUS: &str = "SELECT j.id, j.state, j.channel, j.root, j.actor, j.model, j.note,
        j.progress_ts, j.deadline, j.tool_calls, j.max_tool_calls, j.spend_micros,
        j.max_spend_micros, j.attempts, j.created_at, j.finished_at,
        (SELECT count(*) FROM implementer_directions d
          WHERE d.job_id=j.id AND d.state='pending') AS pending
     FROM implementer_jobs j";

async fn status_by_id<'e>(
    db: impl sqlx::PgExecutor<'e>,
    app: &App,
    id: Uuid,
    lock: &'static str,
) -> sqlx::Result<Option<Status>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{STATUS} WHERE j.id=$1 AND j.team_id=$2 AND j.generation=$3 {lock}"
    )))
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(db)
    .await
}

async fn held(tx: &mut sqlx::PgConnection, app: &App, lease: &Lease) -> sqlx::Result<Held> {
    let held = sqlx::query_as(
        "SELECT state, token, COALESCE(lease_until > clock_timestamp(), false) AS leased,
                deadline > clock_timestamp() AS in_time,
                tool_calls, max_tool_calls, spend_micros, max_spend_micros
         FROM implementer_jobs WHERE id=$1 AND team_id=$2 AND generation=$3
         FOR UPDATE",
    )
    .bind(lease.id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *tx)
    .await?;
    // A job is never deleted while leased; a missing row is a lost lease.
    Ok(held.unwrap_or(Held {
        state: State::Working,
        token: None,
        leased: false,
        in_time: false,
        tool_calls: 0,
        max_tool_calls: 0,
        spend_micros: 0,
        max_spend_micros: 0,
    }))
}

/// Mark every pending direction of `job` too late and return them in order.
async fn too_late(tx: &mut sqlx::PgConnection, job: Uuid) -> sqlx::Result<Vec<Direction>> {
    let mut late: Vec<Direction> = sqlx::query_as(
        "UPDATE implementer_directions SET state='too_late', settled_at=clock_timestamp()
         WHERE job_id=$1 AND state='pending'
         RETURNING seq, event_id, actor, text",
    )
    .bind(job)
    .fetch_all(&mut *tx)
    .await?;
    late.sort_by_key(|d| d.seq);
    Ok(late)
}

/// Start a job for `start`, or return the job this turn or thread already
/// has. One transaction, serialized per installation, so concurrent starts
/// cannot create two jobs or pass `capacity` together.
pub(crate) async fn implementation_start(
    app: &App,
    start: &Start<'_>,
    capacity: i64,
) -> Result<Started, Error> {
    validate(start, &app.config.bot_user_id)?;
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("hoot.implementer:{team}:{generation}"))
        .execute(&mut *tx)
        .await?;
    let origin: Option<Status> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{STATUS} WHERE j.team_id=$1 AND j.generation=$2 AND j.origin=$3"
    )))
    .bind(team)
    .bind(generation)
    .bind(start.origin)
    .fetch_optional(&mut *tx)
    .await?;
    let thread: Option<Status> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{STATUS} WHERE j.team_id=$1 AND j.generation=$2 AND j.channel=$3 AND j.root=$4
           AND j.state IN ('queued','working','blocked')"
    )))
    .bind(team)
    .bind(generation)
    .bind(start.channel)
    .bind(start.root)
    .fetch_optional(&mut *tx)
    .await?;
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM implementer_jobs
         WHERE team_id=$1 AND generation=$2 AND state IN ('queued','working','blocked')",
    )
    .bind(team)
    .bind(generation)
    .fetch_one(&mut *tx)
    .await?;
    let decision = admit(
        start,
        &app.config.bot_user_id,
        origin.as_ref(),
        thread.as_ref(),
        active,
        capacity,
    )?;
    let started = match decision {
        Admit::Duplicate => Started::Duplicate(origin.expect("duplicate has an origin")),
        Admit::Busy => Started::Busy(thread.expect("busy has a thread job")),
        Admit::New => {
            let id = Uuid::new_v4();
            let run_time = start.limits.run_time.as_secs_f64();
            sqlx::query(
                "INSERT INTO implementer_jobs(id,team_id,generation,channel,root,actor,origin,
                    model,task,deadline,max_tool_calls,max_spend_micros,model_pin,
                    scope_revision,sandbox_revision)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,
                    clock_timestamp() + make_interval(secs => $10),$11,$12,$13,$14,$15)",
            )
            .bind(id)
            .bind(team)
            .bind(generation)
            .bind(start.channel)
            .bind(start.root)
            .bind(start.actor)
            .bind(start.origin)
            .bind(start.model)
            .bind(start.task)
            .bind(run_time)
            .bind(start.limits.tool_calls)
            .bind(start.limits.spend_micros)
            .bind(start.grant.map(|grant| sqlx::types::Json(grant.pin)))
            .bind(start.grant.map(|grant| grant.scope_revision))
            .bind(start.grant.map(|grant| grant.sandbox_revision))
            .execute(&mut *tx)
            .await?;
            let status = status_by_id(&mut *tx, app, id, "").await?;
            Started::Admitted(status.ok_or(sqlx::Error::RowNotFound)?)
        }
    };
    tx.commit().await?;
    Ok(started)
}

/// The stored progress of the job `control` names. Reads PostgreSQL only.
pub(crate) async fn implementation_status(
    app: &App,
    control: &Control<'_>,
) -> Result<Status, Error> {
    let job = status_by_id(&app.db, app, control.job, "").await?;
    bind(job.as_ref(), control, false)?;
    Ok(job.expect("bound job exists"))
}

/// Queue `text` for the job `control` names, once per Slack `event_id`.
pub(crate) async fn implementation_steer(
    app: &App,
    control: &Control<'_>,
    event_id: &str,
    text: &str,
) -> Result<Ack, Error> {
    let text = direction(text)?;
    if blank(event_id) {
        return Err(Refusal::InvalidRequest.into());
    }
    let mut tx = app.db.begin().await?;
    // A share lock waits for a finish or stop in progress, so a direction is
    // never queued on a job that has just closed.
    let job = status_by_id(&mut *tx, app, control.job, "FOR SHARE OF j").await?;
    bind(job.as_ref(), control, false)?;
    let job = job.expect("bound job exists");
    let existing = |seq: Option<i64>| {
        sqlx::query_as::<_, (i64, String, i64)>(
            "SELECT d.seq, d.state,
                (SELECT count(*) FROM implementer_directions p
                  WHERE p.job_id=d.job_id AND p.state='pending' AND p.seq<=d.seq)
             FROM implementer_directions d
             WHERE d.job_id=$1 AND (d.event_id=$2 OR d.seq=$3)",
        )
        .bind(job.id)
        .bind(event_id)
        .bind(seq)
    };
    let duplicate = existing(None).fetch_optional(&mut *tx).await?;
    let (seq, state, position, duplicate) = match duplicate {
        Some((seq, state, position)) => (seq, state, position, true),
        None => {
            bind(Some(&job), control, true)?;
            let inserted: Option<i64> = sqlx::query_scalar(
                "INSERT INTO implementer_directions(job_id,event_id,actor,text)
                 VALUES ($1,$2,$3,$4)
                 ON CONFLICT (job_id,event_id) DO NOTHING RETURNING seq",
            )
            .bind(job.id)
            .bind(event_id)
            .bind(control.actor)
            .bind(text)
            .fetch_optional(&mut *tx)
            .await?;
            let row = existing(inserted).fetch_one(&mut *tx).await?;
            (row.0, row.1, row.2, inserted.is_none())
        }
    };
    tx.commit().await?;
    Ok(Ack {
        job: job.id,
        seq,
        state: DirectionState::try_from(state).map_err(|e| sqlx::Error::Decode(e.into()))?,
        duplicate,
        position,
    })
}

/// Stop the job `control` names, queued or running, at once.
pub(crate) async fn implementation_stop(app: &App, control: &Control<'_>) -> Result<Status, Error> {
    let mut tx = app.db.begin().await?;
    let job = status_by_id(&mut *tx, app, control.job, "FOR UPDATE OF j").await?;
    bind(job.as_ref(), control, true)?;
    sqlx::query(
        "UPDATE implementer_jobs SET state='stopped', token=NULL, lease_until=NULL,
            finished_at=clock_timestamp(), updated_at=clock_timestamp()
         WHERE id=$1",
    )
    .bind(control.job)
    .execute(&mut *tx)
    .await?;
    too_late(&mut tx, control.job).await?;
    let status = status_by_id(&mut *tx, app, control.job, "").await?;
    tx.commit().await?;
    signal(control.job);
    Ok(status.ok_or(sqlx::Error::RowNotFound)?)
}

/// Record the Slack message that shows the job's progress. Set once; the
/// same ts again is accepted, another one is not.
pub(crate) async fn record_progress_message(app: &App, job: Uuid, ts: &str) -> Result<bool, Error> {
    if blank(ts) {
        return Err(Refusal::InvalidRequest.into());
    }
    let updated = sqlx::query(
        "UPDATE implementer_jobs SET progress_ts=$4, updated_at=clock_timestamp()
         WHERE id=$1 AND team_id=$2 AND generation=$3 AND (progress_ts IS NULL OR progress_ts=$4)",
    )
    .bind(job)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(ts)
    .execute(&app.db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

/// Claim the oldest queued job with a fresh lease. Queued jobs past their
/// deadline expire instead, and their directions are too late.
pub(crate) async fn claim(app: &App) -> Result<Option<Lease>, Error> {
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let mut tx = app.db.begin().await?;
    let expired: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE implementer_jobs SET state='expired', finished_at=clock_timestamp(),
            updated_at=clock_timestamp()
         WHERE team_id=$1 AND generation=$2 AND state='queued' AND deadline<=clock_timestamp()
         RETURNING id",
    )
    .bind(team)
    .bind(generation)
    .fetch_all(&mut *tx)
    .await?;
    for id in expired {
        too_late(&mut tx, id).await?;
    }
    let token = Uuid::new_v4();
    let claimed: Option<Claimed> = sqlx::query_as(
        "WITH next AS (
            SELECT id FROM implementer_jobs
            WHERE team_id=$1 AND generation=$2 AND state='queued' AND deadline>clock_timestamp()
            ORDER BY created_at, id LIMIT 1
            FOR UPDATE SKIP LOCKED
         )
         UPDATE implementer_jobs j SET state='working', token=$3,
            lease_until=least(clock_timestamp() + interval '30 seconds', j.deadline),
            attempts=j.attempts+1, note='', updated_at=clock_timestamp()
         FROM next WHERE j.id=next.id
         RETURNING j.id, j.channel, j.root, j.actor, j.model, j.task, j.deadline, j.attempts,
            j.model_pin, j.scope_revision, j.sandbox_revision, j.progress_ts",
    )
    .bind(team)
    .bind(generation)
    .bind(token)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(claimed.map(|c| Lease {
        id: c.id,
        token,
        channel: c.channel,
        root: c.root,
        actor: c.actor,
        model: c.model,
        task: c.task,
        deadline: c.deadline,
        attempts: c.attempts,
        // A pin that no longer reads is no pin: the job is never dispatched.
        pin: c.model_pin.and_then(|pin| serde_json::from_value(pin).ok()),
        scope_revision: c.scope_revision,
        sandbox_revision: c.sandbox_revision,
        progress_ts: c.progress_ts,
        stopped: subscribe(c.id, token),
    }))
}

/// Extend the lease, never past the deadline. False once the lease, the
/// job or the deadline is gone, including after a stop in any process.
pub(crate) async fn renew(app: &App, lease: &Lease) -> sqlx::Result<bool> {
    let renewed = sqlx::query(
        "UPDATE implementer_jobs
            SET lease_until=least(clock_timestamp() + interval '30 seconds', deadline)
         WHERE id=$1 AND token=$2 AND team_id=$3 AND generation=$4
           AND state IN ('working','blocked')
           AND lease_until>clock_timestamp() AND deadline>clock_timestamp()",
    )
    .bind(lease.id)
    .bind(lease.token)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .execute(&app.db)
    .await?;
    Ok(renewed.rows_affected() == 1)
}

/// Store what the job is doing and a short note for its status.
pub(crate) async fn report(
    app: &App,
    lease: &Lease,
    activity: Activity,
    note: &str,
) -> Result<(), Error> {
    if too_long(note, MAX_NOTE_BYTES) {
        return Err(Refusal::InvalidRequest.into());
    }
    let mut tx = app.db.begin().await?;
    held(&mut tx, app, lease).await?.check(lease.token, true)?;
    let state = match activity {
        Activity::Working => State::Working,
        Activity::Blocked => State::Blocked,
    };
    sqlx::query(
        "UPDATE implementer_jobs SET state=$2, note=$3, updated_at=clock_timestamp() WHERE id=$1",
    )
    .bind(lease.id)
    .bind(state.as_str())
    .bind(note.trim())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn usage(
    tx: &mut sqlx::PgConnection,
    sql: &'static str,
    id: Uuid,
    add: i64,
) -> sqlx::Result<Usage> {
    sqlx::query_as(sql)
        .bind(id)
        .bind(add)
        .fetch_one(&mut *tx)
        .await
}

/// Count one tool call before it runs, or refuse it once the job is out of
/// calls or time.
pub(crate) async fn tool_call(app: &App, lease: &Lease) -> Result<Usage, Error> {
    let mut tx = app.db.begin().await?;
    let held = held(&mut tx, app, lease).await?;
    held.check(lease.token, true)?;
    if !held.in_time {
        return Err(Refusal::DeadlinePassed.into());
    }
    if held.tool_calls >= held.max_tool_calls {
        return Err(Refusal::ToolCallLimit.into());
    }
    let used = usage(
        &mut tx,
        "UPDATE implementer_jobs SET tool_calls=tool_calls+$2::int WHERE id=$1
         RETURNING tool_calls, max_tool_calls, spend_micros, max_spend_micros",
        lease.id,
        1,
    )
    .await?;
    tx.commit().await?;
    Ok(used)
}

/// Add what a model turn cost. It was spent, so it is recorded even past the
/// limit; the worker stops once [`Usage::spend_left`] is false.
pub(crate) async fn spend(app: &App, lease: &Lease, micros: i64) -> Result<Usage, Error> {
    if micros < 0 {
        return Err(Refusal::InvalidRequest.into());
    }
    let mut tx = app.db.begin().await?;
    held(&mut tx, app, lease).await?.check(lease.token, false)?;
    let used = usage(
        &mut tx,
        "UPDATE implementer_jobs SET spend_micros=spend_micros+$2 WHERE id=$1
         RETURNING tool_calls, max_tool_calls, spend_micros, max_spend_micros",
        lease.id,
        micros,
    )
    .await?;
    tx.commit().await?;
    Ok(used)
}

/// What the job has used so far, without adding anything.
pub(crate) async fn used(app: &App, lease: &Lease) -> Result<Usage, Error> {
    let mut tx = app.db.begin().await?;
    let held = held(&mut tx, app, lease).await?;
    held.check(lease.token, true)?;
    if !held.in_time {
        return Err(Refusal::DeadlinePassed.into());
    }
    tx.commit().await?;
    Ok(Usage {
        tool_calls: held.tool_calls,
        max_tool_calls: held.max_tool_calls,
        spend_micros: held.spend_micros,
        max_spend_micros: held.max_spend_micros,
    })
}

/// The newest job of a thread, final or not, so a control in the thread can
/// name it without its id. Reads PostgreSQL only.
pub(crate) async fn latest(app: &App, channel: &str, root: &str) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM implementer_jobs
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .bind(root)
    .fetch_optional(&app.db)
    .await
}

/// A job's stored status by id alone, for the host's own bookkeeping, such
/// as updating its progress message. Never for a control.
pub(crate) async fn stored(app: &App, id: Uuid) -> sqlx::Result<Option<Status>> {
    status_by_id(&app.db, app, id, "").await
}

/// Take every pending direction, in order, before the next model turn. Each
/// direction is taken once.
pub(crate) async fn take_pending(app: &App, lease: &Lease) -> Result<Vec<Direction>, Error> {
    let mut tx = app.db.begin().await?;
    held(&mut tx, app, lease).await?.check(lease.token, true)?;
    let mut taken: Vec<Direction> = sqlx::query_as(
        "UPDATE implementer_directions SET state='applied', settled_at=clock_timestamp()
         WHERE job_id=$1 AND state='pending'
         RETURNING seq, event_id, actor, text",
    )
    .bind(lease.id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    taken.sort_by_key(|d| d.seq);
    Ok(taken)
}

/// End the job with `outcome`, unless directions arrived that it must still
/// apply. Checking for them and closing are one transaction, so a direction
/// is either taken here or reported too late, never lost.
pub(crate) async fn finish(app: &App, lease: &Lease, outcome: Outcome) -> Result<Finished, Error> {
    let mut tx = app.db.begin().await?;
    let held = held(&mut tx, app, lease).await?;
    // A worker may close a job whose lease just ran out, but not one that
    // was stopped, reconciled or claimed again.
    held.check(lease.token, false)?;
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM implementer_directions WHERE job_id=$1 AND state='pending')",
    )
    .bind(lease.id)
    .fetch_one(&mut *tx)
    .await?;
    let finished = match settle(outcome, pending, held.budget_left() && held.leased) {
        Settle::Continue => {
            let mut taken: Vec<Direction> = sqlx::query_as(
                "UPDATE implementer_directions SET state='applied', settled_at=clock_timestamp()
                 WHERE job_id=$1 AND state='pending'
                 RETURNING seq, event_id, actor, text",
            )
            .bind(lease.id)
            .fetch_all(&mut *tx)
            .await?;
            taken.sort_by_key(|d| d.seq);
            Finished::Continue(taken)
        }
        Settle::Close => {
            sqlx::query(
                "UPDATE implementer_jobs SET state=$2, token=NULL, lease_until=NULL,
                    finished_at=clock_timestamp(), updated_at=clock_timestamp()
                 WHERE id=$1",
            )
            .bind(lease.id)
            .bind(outcome.state().as_str())
            .execute(&mut *tx)
            .await?;
            let too_late = too_late(&mut tx, lease.id).await?;
            let status = status_by_id(&mut *tx, app, lease.id, "")
                .await?
                .ok_or(sqlx::Error::RowNotFound)?;
            Finished::Closed {
                status: Box::new(status),
                too_late,
            }
        }
    };
    tx.commit().await?;
    Ok(finished)
}

/// Put a job that has not acted yet back in the queue. Its deadline, limits
/// and what it used stay as they are.
pub(crate) async fn retry(app: &App, lease: &Lease) -> Result<(), Error> {
    let mut tx = app.db.begin().await?;
    held(&mut tx, app, lease).await?.check(lease.token, true)?;
    sqlx::query(
        "UPDATE implementer_jobs SET state='queued', token=NULL, lease_until=NULL, note='',
            updated_at=clock_timestamp()
         WHERE id=$1",
    )
    .bind(lease.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// On startup, close jobs whose lease ran out while they worked: expired if
/// their deadline passed, interrupted otherwise. They are never run again,
/// so nothing they wrote or posted repeats. Queued jobs stay queued. Safe to
/// call at any time: a live lease is never touched.
pub(crate) async fn reconcile(app: &App) -> sqlx::Result<Reconciled> {
    let mut tx = app.db.begin().await?;
    let closed: Vec<(Uuid, String)> = sqlx::query_as(
        "UPDATE implementer_jobs SET
            state=CASE WHEN deadline<=clock_timestamp() THEN 'expired' ELSE 'interrupted' END,
            token=NULL, lease_until=NULL, finished_at=clock_timestamp(),
            updated_at=clock_timestamp()
         WHERE team_id=$1 AND generation=$2 AND state IN ('working','blocked')
           AND lease_until<=clock_timestamp()
         RETURNING id, state",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_all(&mut *tx)
    .await?;
    let mut reconciled = Reconciled::default();
    for (id, state) in closed {
        too_late(&mut tx, id).await?;
        if state == "expired" {
            reconciled.expired += 1;
        } else {
            reconciled.interrupted += 1;
        }
    }
    tx.commit().await?;
    if reconciled != Reconciled::default() {
        tracing::info!(
            event = "implementer.reconcile",
            interrupted = reconciled.interrupted,
            expired = reconciled.expired,
            "closed implementer jobs whose lease ran out"
        );
    }
    Ok(reconciled)
}

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod tests;
