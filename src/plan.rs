//! Bounded, public progress snapshots for meaningful multi-step requests.
//! The snapshot is model-authored plain text with host validation; secrets,
//! mentions, URLs and provider content never belong in a plan.
use crate::{App, Delivery, EditDelivery, Job};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use rig_core::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;
use tokio::task::yield_now;
use uuid::Uuid;

const FIELD: &str = "plan_snapshot";
pub(crate) const GATE: Duration = Duration::from_millis(500);
const EDIT_GAP_SECS: u64 = 2;
const CLAIM_SECS: i64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(crate = "rig_core::schemars", inline)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Complete,
    Error,
}
impl PlanStatus {
    fn slack(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Complete => "complete",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(crate = "rig_core::schemars", inline)]
#[serde(deny_unknown_fields)]
pub struct PlanTask {
    /// Stable opaque task identifier.
    #[schemars(length(min = 1, max = 32))]
    pub id: String,
    /// Short public task name.
    #[schemars(length(min = 1, max = 100))]
    pub title: String,
    /// Task state: pending, in_progress, complete or error.
    pub status: PlanStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(crate = "rig_core::schemars", inline)]
#[serde(deny_unknown_fields)]
pub struct PlanSnapshot {
    /// Short public title for this checklist.
    #[schemars(length(min = 1, max = 120))]
    pub title: String,
    /// Two to eight distinct tasks in display order.
    #[schemars(length(min = 2, max = 8))]
    pub tasks: Vec<PlanTask>,
}

fn safe_text(value: &str, max: usize) -> bool {
    let lower = value.to_ascii_lowercase();
    !value.trim().is_empty()
        && value.trim() == value
        && value.chars().count() <= max
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '@'))
        && !lower.contains("http://")
        && !lower.contains("https://")
        && !lower.contains("www.")
        && crate::notes::validate(value).is_ok()
        && !lower.contains("sk-or-")
        && ![
            "api_key",
            "credential",
            "credentials",
            "api key",
            "access key",
            "token",
            "secret",
            "password",
        ]
        .iter()
        .any(|label| {
            lower
                .split(label)
                .skip(1)
                .any(|tail| tail.trim_start().starts_with([':', '=']))
        })
        && !lower.contains("xox")
        && !lower.contains("ghp_")
        && !value
            .split(|c: char| !c.is_ascii_digit())
            .any(|d| d.len() >= 12)
}

fn safe_id(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl PlanSnapshot {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if !safe_text(&self.title, 120) {
            return Err("invalid_title");
        }
        if !(2..=8).contains(&self.tasks.len()) {
            return Err("invalid_task_count");
        }
        let mut ids = HashSet::new();
        for task in &self.tasks {
            if !safe_id(&task.id) || !ids.insert(task.id.as_str()) {
                return Err("invalid_task_id");
            }
            if !safe_text(&task.title, 100) {
                return Err("invalid_task_title");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum PlanAck {
    Accepted { revision: u64 },
    Unchanged { revision: u64 },
    Rejected(&'static str),
}

impl PlanAck {
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Accepted { revision } => {
                json!({"status":"accepted","revision":revision}).to_string()
            }
            Self::Unchanged { revision } => {
                json!({"status":"unchanged","revision":revision}).to_string()
            }
            Self::Rejected(reason) => json!({"status":"error","reason":reason}).to_string(),
        }
    }
}

/// Optional in-process sink used by Rig unit tests before storage is attached.
#[async_trait::async_trait]
pub(crate) trait PlanSink: Send + Sync {
    async fn record(&self, snapshot: &PlanSnapshot) -> Result<PlanAck, &'static str>;
}

tokio::task_local! {
    static READ_STARTED: std::time::Instant;
}
pub(crate) async fn timed<F: std::future::Future>(future: F) -> F::Output {
    READ_STARTED.scope(std::time::Instant::now(), future).await
}
fn elapsed() -> Duration {
    READ_STARTED
        .try_with(|started| started.elapsed())
        .unwrap_or(GATE)
}

#[derive(Debug, Clone)]
struct Rendered {
    title: String,
    tasks: Vec<(String, String, &'static str)>,
}

fn generic_waiting() -> Rendered {
    Rendered {
        title: "Waiting for your input".into(),
        tasks: vec![
            (
                "wait".into(),
                "Waiting for your input".into(),
                "in_progress",
            ),
            (
                "resume".into(),
                "Continue after you respond".into(),
                "pending",
            ),
        ],
    }
}

fn generic_stopped() -> PlanSnapshot {
    PlanSnapshot {
        title: "Work stopped".into(),
        tasks: vec![
            PlanTask {
                id: "stopped".into(),
                title: "Work stopped".into(),
                status: PlanStatus::Pending,
            },
            PlanTask {
                id: "followup".into(),
                title: "Request a new task when ready".into(),
                status: PlanStatus::Pending,
            },
        ],
    }
}

fn render(snapshot: &PlanSnapshot, state: &str) -> Rendered {
    match state {
        "waiting" => generic_waiting(),
        "stopped" | "done" | "failed" => {
            let title = match state {
                "stopped" => "Work stopped",
                "failed" => "Could not finish",
                _ => snapshot.title.as_str(),
            };
            let tasks = snapshot
                .tasks
                .iter()
                .map(|task| {
                    let status = match state {
                        "done"
                            if task.status == PlanStatus::InProgress
                                || task.id == "hoot_host_response" =>
                        {
                            "complete"
                        }
                        "done" => task.status.slack(),
                        "failed" if task.status == PlanStatus::InProgress => "error",
                        "stopped" if task.status == PlanStatus::InProgress => "pending",
                        _ => task.status.slack(),
                    };
                    (task.id.clone(), task.title.clone(), status)
                })
                .collect();
            Rendered {
                title: title.into(),
                tasks,
            }
        }
        _ => Rendered {
            title: snapshot.title.clone(),
            tasks: snapshot
                .tasks
                .iter()
                .map(|t| (t.id.clone(), t.title.clone(), t.status.slack()))
                .collect(),
        },
    }
}

pub(crate) fn body(
    channel: &str,
    root: &str,
    snapshot: &PlanSnapshot,
    state: &str,
    ts: Option<&str>,
) -> Value {
    let rendered = render(snapshot, state);
    let tasks: Vec<Value> = rendered
        .tasks
        .iter()
        .map(|(id, title, status)| json!({"task_id": id, "title": title, "status": status}))
        .collect();
    let complete = rendered
        .tasks
        .iter()
        .filter(|(_, _, s)| *s == "complete")
        .count();
    let progress = rendered
        .tasks
        .iter()
        .filter(|(_, _, s)| *s == "in_progress")
        .count();
    let total = rendered.tasks.len();
    let text = format!(
        "Plan: {} ({complete} of {total} complete{})",
        rendered.title,
        if progress > 0 {
            format!(", {progress} in progress")
        } else {
            String::new()
        }
    );
    let block = json!({"type":"plan","title":rendered.title,"tasks":tasks});
    let mut value = json!({
        "channel": channel,
        "text": text,
        "blocks": [block],
        "parse": "none",
        "unfurl_links": false,
        "unfurl_media": false
    });
    if let Some(ts) = ts {
        value["ts"] = json!(ts);
    } else {
        value["thread_ts"] = json!(root);
    }
    value
}

fn seal(app: &App, id: Uuid, snapshot: &PlanSnapshot) -> Result<Vec<u8>> {
    let raw = serde_json::to_vec(snapshot)?;
    crate::visuals::seal(&app.config, id, FIELD, &raw)
}
fn open(app: &App, id: Uuid, sealed: &[u8]) -> Result<PlanSnapshot> {
    let raw = crate::visuals::open_unlabelled(&app.config, id, FIELD, sealed)?;
    Ok(serde_json::from_slice(&raw)?)
}

fn grants_live(pinned: &Value, live: &Value) -> bool {
    let Some(pinned) = pinned.as_array() else {
        return false;
    };
    let Some(live) = live.as_array() else {
        return false;
    };
    pinned.iter().all(|grant| {
        live.iter().any(|candidate| {
            candidate["approved"] == true
                && candidate["plugin"] == grant["plugin"]
                && candidate["connection"] == grant["connection"]
                && candidate["operation"] == grant["operation"]
                && candidate["resource"] == grant["resource"]
                && candidate["capabilities"] == grant["capabilities"]
                && candidate["revision"] == grant["revision"]
        })
    })
}

async fn authorized_job(app: &App, job: &Job) -> Option<(Uuid, Value, DateTime<Utc>)> {
    let row: Option<(Uuid, Option<Value>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT coalesce(r.edit_of,r.id), r.grants, r.expires_at FROM queue_runs r
         JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
         WHERE r.id=$1 AND r.token=$2 AND r.team_id=$3 AND r.generation=$4
           AND w.active AND r.stage='read' AND r.lease_until>clock_timestamp()
           AND r.expires_at>clock_timestamp()",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&app.db)
    .await
    .ok()?;
    row.map(|(origin, grants, expires)| (origin, grants.unwrap_or_else(|| json!([])), expires))
}

pub(crate) async fn origin_for(app: &App, job: &Job) -> Uuid {
    sqlx::query_scalar("SELECT coalesce(edit_of,id) FROM queue_runs WHERE id=$1")
        .bind(job.id)
        .fetch_optional(&app.db)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| job.edit_of.unwrap_or(job.id))
}

#[derive(sqlx::FromRow)]
struct PlanRow {
    id: Uuid,
    channel: String,
    root: String,
    grants: Value,
    sealed: Vec<u8>,
    revision: i64,
    delivered_revision: i64,
    plan_ts: Option<String>,
    state: String,
    claim: Option<Uuid>,
    claim_kind: Option<String>,
    claim_until: Option<DateTime<Utc>>,
    ready_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    active: Option<bool>,
    live_grants: Option<Value>,
}

const SELECT_PLAN: &str = "SELECT p.id,p.channel,p.root,p.grants,p.sealed,p.revision,
    p.delivered_revision,p.plan_ts,p.state,p.claim,p.claim_kind,p.claim_until,p.ready_at,
    p.expires_at,p.created_at,w.active,w.grants AS live_grants
    FROM queue_plans p
    LEFT JOIN channel_workspace w ON
      (w.team_id,w.generation,w.channel,w.scope_revision)
      = (p.team_id,p.generation,p.channel,p.scope_revision)";

fn host_snapshot(snapshot: &PlanSnapshot) -> bool {
    snapshot
        .tasks
        .iter()
        .all(|task| task.id.starts_with("hoot_host_"))
}

pub(crate) async fn record(app: &App, job: &Job, snapshot: &PlanSnapshot) -> PlanAck {
    if job.quiet.load(std::sync::atomic::Ordering::Relaxed) {
        return PlanAck::Rejected("quiet_run");
    }
    if snapshot
        .tasks
        .iter()
        .any(|task| task.id.starts_with("hoot_host_"))
    {
        return PlanAck::Rejected("reserved_task_id");
    }
    record_with(app, job, snapshot, false).await
}

pub(crate) async fn record_host(app: &App, job: &Job, snapshot: &PlanSnapshot) -> PlanAck {
    record_with(app, job, snapshot, true).await
}

async fn record_with(app: &App, job: &Job, snapshot: &PlanSnapshot, host: bool) -> PlanAck {
    if let Err(reason) = snapshot.validate() {
        return PlanAck::Rejected(reason);
    }
    let Some((origin, grants, expires_at)) = authorized_job(app, job).await else {
        return PlanAck::Rejected("stale");
    };
    let mut tx = match app.db.begin().await {
        Ok(tx) => tx,
        Err(_) => return PlanAck::Rejected("storage_unavailable"),
    };
    let _ = sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(origin.to_string())
        .execute(&mut *tx)
        .await;
    let existing: Option<(Uuid, Vec<u8>, i64, String)> = sqlx::query_as(
        "SELECT id,sealed,revision,state FROM queue_plans
         WHERE origin_run_id=$1 AND team_id=$2 AND generation=$3 FOR UPDATE",
    )
    .bind(origin)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *tx)
    .await
    .ok()
    .flatten();
    let ack = if let Some((id, sealed, revision, state)) = existing {
        if !matches!(state.as_str(), "active" | "waiting") {
            let _ = tx.rollback().await;
            return PlanAck::Rejected("closed");
        }
        let previous = open(app, id, &sealed).ok();
        if previous.as_ref() == Some(snapshot)
            || (host && !previous.as_ref().is_some_and(host_snapshot))
        {
            let _ = tx.commit().await;
            return PlanAck::Unchanged {
                revision: revision as u64,
            };
        }
        let Ok(sealed) = seal(app, id, snapshot) else {
            let _ = tx.rollback().await;
            return PlanAck::Rejected("storage_unavailable");
        };
        let next = revision + 1;
        let changed = sqlx::query(
            "UPDATE queue_plans SET sealed=$2,revision=$3,updated_at=clock_timestamp()
             WHERE id=$1 AND state IN ('active','waiting')",
        )
        .bind(id)
        .bind(sealed)
        .bind(next)
        .execute(&mut *tx)
        .await;
        if !matches!(changed, Ok(r) if r.rows_affected() == 1) {
            let _ = tx.rollback().await;
            return PlanAck::Rejected("stale");
        }
        PlanAck::Accepted {
            revision: next as u64,
        }
    } else {
        let id = Uuid::new_v4();
        let Ok(sealed) = seal(app, id, snapshot) else {
            let _ = tx.rollback().await;
            return PlanAck::Rejected("storage_unavailable");
        };
        let elapsed_ms = elapsed().as_millis().min(1_000_000) as i64;
        let inserted = sqlx::query(
            "INSERT INTO queue_plans
              (id,origin_run_id,team_id,generation,channel,root,scope_revision,actor,grants,sealed,expires_at,created_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,
               clock_timestamp()-($12::bigint * interval '1 millisecond'))",
        )
        .bind(id)
        .bind(origin)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&job.channel)
        .bind(&job.root)
        .bind(job.scope_revision)
        .bind(&job.actor)
        .bind(grants)
        .bind(sealed)
        .bind(expires_at)
        .bind(elapsed_ms)
        .execute(&mut *tx)
        .await;
        if inserted.is_err() {
            let _ = tx.rollback().await;
            return PlanAck::Rejected("storage_unavailable");
        }
        PlanAck::Accepted { revision: 1 }
    };
    if tx.commit().await.is_err() {
        return PlanAck::Rejected("storage_unavailable");
    }
    if elapsed() >= GATE {
        let _ = sync(app, origin, Some(job), false).await;
    }
    ack
}

struct Claimed {
    row: PlanRow,
    snapshot: PlanSnapshot,
    claim: Uuid,
    post: bool,
}

async fn claim_next(app: &App, origin: Uuid, force: bool) -> Option<Claimed> {
    let mut tx = app.db.begin().await.ok()?;
    let row: Option<PlanRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT_PLAN} WHERE p.origin_run_id=$1 AND p.team_id=$2 AND p.generation=$3 FOR UPDATE OF p"
    )))
    .bind(origin)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *tx)
    .await
    .ok()
    .flatten();
    let Some(mut row) = row else {
        let _ = tx.commit().await;
        return None;
    };
    if row.active != Some(true)
        || !grants_live(&row.grants, row.live_grants.as_ref().unwrap_or(&json!([])))
    {
        let _ = sqlx::query(
            "UPDATE queue_plans SET state='suppressed',claim=NULL,updated_at=clock_timestamp()
             WHERE id=$1 AND state IN ('active','waiting','done','stopped','failed')",
        )
        .bind(row.id)
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
        return None;
    }
    if matches!(
        row.state.as_str(),
        "suppressed" | "unsupported" | "uncertain" | "closed"
    ) {
        let _ = tx.commit().await;
        return None;
    }
    let now = Utc::now();
    if let Some(claim) = row.claim {
        if row.claim_until.is_some_and(|until| until > now) {
            let _ = tx.commit().await;
            return None;
        }
        if row.claim_kind.as_deref() == Some("post") && row.plan_ts.is_none() {
            let _ = sqlx::query(
                "UPDATE queue_plans SET state='uncertain',claim=NULL,claim_kind=NULL,
                    claim_revision=NULL,claim_until=NULL,updated_at=clock_timestamp()
                 WHERE id=$1 AND claim=$2",
            )
            .bind(row.id)
            .bind(claim)
            .execute(&mut *tx)
            .await;
            let _ = tx.commit().await;
            return None;
        }
        let _ = sqlx::query(
            "UPDATE queue_plans SET claim=NULL,claim_kind=NULL,claim_revision=NULL,
                claim_until=NULL,updated_at=clock_timestamp() WHERE id=$1 AND claim=$2",
        )
        .bind(row.id)
        .bind(claim)
        .execute(&mut *tx)
        .await;
        row.claim = None;
    }
    if row.expires_at <= now {
        let _ = tx.commit().await;
        return None;
    }
    let terminal = matches!(row.state.as_str(), "done" | "stopped" | "failed");
    let post = row.plan_ts.is_none();
    if post && !terminal && row.created_at + chrono::Duration::milliseconds(500) > now {
        let _ = tx.commit().await;
        return None;
    }
    if post && terminal {
        let _ = sqlx::query(
            "UPDATE queue_plans SET delivered_revision=revision,updated_at=clock_timestamp()
             WHERE id=$1",
        )
        .bind(row.id)
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
        return None;
    }
    if row.delivered_revision >= row.revision {
        let _ = tx.commit().await;
        return None;
    }
    if !post && !force && row.ready_at > now {
        let _ = tx.commit().await;
        return None;
    }
    let Ok(snapshot) = open(app, row.id, &row.sealed) else {
        let _ = sqlx::query(
            "UPDATE queue_plans SET state='closed',claim=NULL,updated_at=clock_timestamp() WHERE id=$1",
        )
        .bind(row.id)
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
        return None;
    };
    let claim = Uuid::new_v4();
    let kind = if post { "post" } else { "edit" };
    let claimed = sqlx::query(
        "UPDATE queue_plans SET claim=$2,claim_kind=$3,claim_revision=$4,
            claim_until=clock_timestamp()+($5::bigint * interval '1 second'),
            updated_at=clock_timestamp()
         WHERE id=$1 AND claim IS NULL",
    )
    .bind(row.id)
    .bind(claim)
    .bind(kind)
    .bind(row.revision)
    .bind(CLAIM_SECS)
    .execute(&mut *tx)
    .await;
    let ok = matches!(claimed, Ok(r) if r.rows_affected() == 1);
    let _ = tx.commit().await;
    if !ok {
        return None;
    }
    Some(Claimed {
        row,
        snapshot,
        claim,
        post,
    })
}

async fn finish_claim(
    app: &App,
    item: &Claimed,
    result: Result<(), (&'static str, u32)>,
) -> Result<()> {
    let mut tx = app.db.begin().await?;
    if item.post {
        match result {
            Ok(()) => {
                sqlx::query(
                    "UPDATE queue_plans SET plan_ts=$3,delivered_revision=claim_revision,claim=NULL,
                        claim_kind=NULL,claim_revision=NULL,claim_until=NULL,
                        ready_at=clock_timestamp()+($4::bigint * interval '1 second'),
                        attempts=attempts+1,updated_at=clock_timestamp()
                     WHERE id=$1 AND claim=$2 AND claim_kind='post'",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .bind(item.row.plan_ts.clone().unwrap_or_default())
                .bind(EDIT_GAP_SECS as i64)
                .execute(&mut *tx)
                .await?;
            }
            Err(("retry", delay)) => {
                sqlx::query(
                    "UPDATE queue_plans SET claim=NULL,claim_kind=NULL,claim_revision=NULL,
                        claim_until=NULL,attempts=attempts+1,
                        ready_at=clock_timestamp()+($3::bigint * interval '1 second'),
                        updated_at=clock_timestamp() WHERE id=$1 AND claim=$2",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .bind(i64::from(delay.max(1)))
                .execute(&mut *tx)
                .await?;
            }
            Err(("uncertain", _)) => {
                sqlx::query(
                    "UPDATE queue_plans SET state='uncertain',claim=NULL,claim_kind=NULL,
                        claim_revision=NULL,claim_until=NULL,attempts=attempts+1,
                        updated_at=clock_timestamp() WHERE id=$1 AND claim=$2",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .execute(&mut *tx)
                .await?;
            }
            Err((reason, _)) => {
                sqlx::query(
                    "UPDATE queue_plans SET state=$3,claim=NULL,claim_kind=NULL,
                        claim_revision=NULL,claim_until=NULL,attempts=attempts+1,
                        updated_at=clock_timestamp() WHERE id=$1 AND claim=$2",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .bind(
                    if matches!(
                        reason,
                        "target_missing" | "channel_inaccessible" | "installation_invalid"
                    ) {
                        "closed"
                    } else {
                        "unsupported"
                    },
                )
                .execute(&mut *tx)
                .await?;
            }
        }
    } else {
        match result {
            Ok(()) => {
                sqlx::query(
                    "UPDATE queue_plans SET delivered_revision=claim_revision,claim=NULL,
                        claim_kind=NULL,claim_revision=NULL,claim_until=NULL,attempts=attempts+1,
                        ready_at=CASE WHEN revision>claim_revision AND state IN ('done','stopped','failed')
                          THEN clock_timestamp()
                          ELSE clock_timestamp()+($3::bigint * interval '1 second') END,
                        updated_at=clock_timestamp() WHERE id=$1 AND claim=$2 AND claim_kind='edit'",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .bind(EDIT_GAP_SECS as i64)
                .execute(&mut *tx)
                .await?;
            }
            Err(("retry", delay)) => {
                sqlx::query(
                    "UPDATE queue_plans SET claim=NULL,claim_kind=NULL,claim_revision=NULL,
                        claim_until=NULL,attempts=attempts+1,
                        ready_at=clock_timestamp()+($3::bigint * interval '1 second'),
                        updated_at=clock_timestamp() WHERE id=$1 AND claim=$2",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .bind(i64::from(delay.max(1)))
                .execute(&mut *tx)
                .await?;
            }
            Err(("uncertain", _)) => {
                sqlx::query(
                    "UPDATE queue_plans SET claim=NULL,claim_kind=NULL,claim_revision=NULL,
                        claim_until=NULL,attempts=attempts+1,
                        ready_at=clock_timestamp()+interval '5 seconds',
                        updated_at=clock_timestamp() WHERE id=$1 AND claim=$2",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .execute(&mut *tx)
                .await?;
            }
            Err((reason, _)) => {
                sqlx::query(
                    "UPDATE queue_plans SET state=CASE WHEN $3='target_missing' THEN 'closed' ELSE 'unsupported' END,
                        claim=NULL,claim_kind=NULL,claim_revision=NULL,claim_until=NULL,
                        attempts=attempts+1,updated_at=clock_timestamp()
                     WHERE id=$1 AND claim=$2",
                )
                .bind(item.row.id)
                .bind(item.claim)
                .bind(reason)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn sync(app: &App, origin: Uuid, job: Option<&Job>, force: bool) -> Result<()> {
    if let Some(job) = job {
        let Some((db_origin, _, _)) = authorized_job(app, job).await else {
            return Ok(());
        };
        ensure!(db_origin == origin, "plan origin mismatch");
    }
    for _ in 0..4 {
        let Some(mut item) = claim_next(app, origin, force).await else {
            return Ok(());
        };
        if item.post {
            let body = body(
                &item.row.channel,
                &item.row.root,
                &item.snapshot,
                &item.row.state,
                None,
            );
            let delivery = app.slack.plan_post(&body).await;
            let result = match delivery {
                Delivery::Sent(ts) if crate::slack::timestamp(&ts) => {
                    item.row.plan_ts = Some(ts);
                    Ok(())
                }
                Delivery::Sent(_) => Err(("uncertain", 0)),
                Delivery::Retry => Err(("retry", 5)),
                Delivery::Rejected => Err(("unsupported", 0)),
                Delivery::Uncertain => Err(("uncertain", 0)),
            };
            finish_claim(app, &item, result).await?;
            if item.row.plan_ts.is_none() {
                return Ok(());
            }
        } else {
            let Some(ts) = item.row.plan_ts.as_deref() else {
                return Ok(());
            };
            let body = body(
                &item.row.channel,
                &item.row.root,
                &item.snapshot,
                &item.row.state,
                Some(ts),
            );
            let result = match app.slack.plan_update(&body).await {
                EditDelivery::Applied(_) => Ok(()),
                EditDelivery::RetryAfter(seconds) => Err(("retry", seconds)),
                EditDelivery::Uncertain => Err(("uncertain", 0)),
                EditDelivery::Rejected(reason) => Err((reason, 0)),
            };
            finish_claim(app, &item, result).await?;
        }
        if !force {
            yield_now().await;
            return Ok(());
        }
    }
    Ok(())
}

async fn transition(app: &App, job: &Job, state: &str, force: bool) -> Result<()> {
    let Some((origin, _, _)) = authorized_job(app, job).await else {
        return Ok(());
    };
    let mut tx = app.db.begin().await?;
    let current: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id,state FROM queue_plans WHERE origin_run_id=$1 AND team_id=$2 AND generation=$3
         FOR UPDATE",
    )
    .bind(origin)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, old)) = current else {
        tx.commit().await?;
        return Ok(());
    };
    let terminal = matches!(old.as_str(), "done" | "stopped" | "failed");
    if terminal || (state == "done" && old == "waiting") {
        tx.commit().await?;
        return Ok(());
    }
    if old != state {
        let cleaner = if old == "waiting" && matches!(state, "stopped" | "failed") {
            seal(app, id, &generic_stopped()).ok()
        } else {
            None
        };
        if let Some(sealed) = cleaner {
            sqlx::query(
                "UPDATE queue_plans SET state=$2,revision=revision+1,sealed=$4,
                    ready_at=clock_timestamp(),updated_at=clock_timestamp()
                 WHERE id=$1 AND state=$3",
            )
            .bind(id)
            .bind(state)
            .bind(&old)
            .bind(sealed)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE queue_plans SET state=$2,revision=revision+1,ready_at=clock_timestamp(),
                    updated_at=clock_timestamp() WHERE id=$1 AND state=$3",
            )
            .bind(id)
            .bind(state)
            .bind(&old)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    if old != state {
        let _ =
            tokio::time::timeout(Duration::from_secs(1), sync(app, origin, Some(job), force)).await;
    }
    Ok(())
}

pub(crate) async fn waiting(app: &App, job: &Job) -> Result<()> {
    transition(app, job, "waiting", true).await
}
pub(crate) async fn active(app: &App, job: &Job) -> Result<()> {
    transition(app, job, "active", true).await
}
pub(crate) async fn done(app: &App, job: &Job) -> Result<()> {
    transition(app, job, "done", true).await
}
pub(crate) async fn stopped(app: &App, job: &Job) -> Result<()> {
    transition(app, job, "stopped", true).await
}
pub(crate) async fn failed(app: &App, job: &Job) -> Result<()> {
    transition(app, job, "failed", true).await
}

pub(crate) async fn stop_origin(app: &App, origin: Uuid) -> Result<()> {
    let mut tx = app.db.begin().await?;
    let current: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id,state FROM queue_plans WHERE origin_run_id=$1 AND team_id=$2 AND generation=$3
         AND state IN ('active','waiting') FOR UPDATE",
    )
    .bind(origin)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *tx)
    .await?;
    let changed = if let Some((id, old)) = current {
        if old == "waiting" {
            let sealed = seal(app, id, &generic_stopped())?;
            sqlx::query(
                "UPDATE queue_plans SET state='stopped',revision=revision+1,sealed=$2,
                    ready_at=clock_timestamp(),updated_at=clock_timestamp()
                 WHERE id=$1 AND state='waiting'",
            )
            .bind(id)
            .bind(sealed)
            .execute(&mut *tx)
            .await?
        } else {
            sqlx::query(
                "UPDATE queue_plans SET state='stopped',revision=revision+1,ready_at=clock_timestamp(),
                    updated_at=clock_timestamp() WHERE id=$1 AND state='active'",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?
        }
    } else {
        sqlx::query("SELECT 1 WHERE false")
            .execute(&mut *tx)
            .await?
    };
    tx.commit().await?;
    if changed.rows_affected() == 1 {
        let _ = tokio::time::timeout(Duration::from_secs(1), sync(app, origin, None, true)).await;
    }
    Ok(())
}

/// Deliver due plan posts/edits from the worker loop. Never hold DB locks
/// across Slack calls; each plan claims one delivery transition at a time.
pub(crate) async fn sweep(app: &App) -> Result<()> {
    let origins: Vec<Uuid> = sqlx::query_scalar(
        "SELECT origin_run_id FROM queue_plans
         WHERE team_id=$1 AND generation=$2 AND expires_at>now()
           AND state IN ('active','waiting','done','stopped','failed')
           AND delivered_revision<revision
         ORDER BY ready_at,id LIMIT 32",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_all(&app.db)
    .await?;
    for origin in origins {
        let _ = sync(app, origin, None, false).await;
    }
    Ok(())
}

pub(crate) async fn cleanup(app: &App) -> Result<()> {
    sqlx::query(
        "DELETE FROM queue_plans p WHERE p.team_id=$1 AND p.generation=$2 AND
           (p.expires_at<=now() OR NOT EXISTS (
             SELECT 1 FROM queue_runs r WHERE r.id=p.origin_run_id AND r.expires_at>now()))",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .execute(&app.db)
    .await?;
    sqlx::query(
        "DELETE FROM slack_thread_status WHERE team_id=$1 AND generation=$2
           AND updated_at<now()-interval '24 hours'",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .execute(&app.db)
    .await?;
    Ok(())
}
