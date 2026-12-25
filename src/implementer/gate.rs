//! Who may use an Implementer job's sandbox, and whether its result may be
//! posted.
//!
//! The rule is the sandbox policy's own [`policy::decide`], fed from the
//! Implementer's lease instead of a chat run's: the job's token and lease in
//! `implementer_jobs`, its requester, channel and thread, and the scope and
//! sandbox revisions the chat turn offered the Implementer under, stored with
//! the job at admission. Every sandbox operation asks [`JobGate`] again, so a
//! stop, a lost lease, a paused channel or Hoot, a new scope, or the sandbox
//! turned off (or off and on again) refuses the next operation. Every
//! decision is audited like a chat run's sandbox decision, with the job's id.
//!
//! A repository is always denied: [`policy::decide`] denies it before
//! anything else is read.
//!
//! [`deliverable`] runs after the VM is gone and the job is closed. A closed
//! job holds no lease, so only a job its worker closed (succeeded, failed or
//! expired) may post, never one that was stopped or interrupted, and the
//! channel must still allow the sandbox under the same revisions.
use async_trait::async_trait;
use uuid::Uuid;

use super::jobs::Lease;
use crate::App;
use crate::sandbox::ops::Gate;
use crate::sandbox::policy::{self, Action, Decision, Live, Mode, Request};
use crate::sandbox::tools::Policy;

/// The live state of a job, its channel and workspace, read in one query.
const LIVE: &str = "SELECT j.team_id, j.generation, j.channel, j.root, j.actor,
        COALESCE(j.scope_revision, -1) AS run_scope, j.token,
        CASE WHEN j.state IN ('working','blocked') THEN 'read' ELSE j.state END AS stage,
        COALESCE(j.lease_until > clock_timestamp() AND j.deadline > clock_timestamp(), false)
            AS leased,
        w.active AS workspace_active, c.active AS channel_active,
        c.scope_revision AS channel_scope, c.sandbox, c.sandbox_revision,
        j.scope_revision AS opened_scope, j.sandbox_revision AS opened_sandbox
     FROM implementer_jobs j
     LEFT JOIN workspace w ON (w.team_id,w.generation)=(j.team_id,j.generation)
     LEFT JOIN channel_settings c
        ON (c.team_id,c.generation,c.channel)=(j.team_id,j.generation,j.channel)
     WHERE j.id=$1 AND j.team_id=$2 AND j.generation=$3
     FOR SHARE OF j";

/// The token a closed job is checked with. A closed job holds no lease; see
/// [`deliverable`].
const CLOSED: Uuid = Uuid::nil();

/// Who the job is and what it was granted, as the worker holds them.
#[derive(Clone, Debug)]
pub(crate) struct Holder {
    pub job: Uuid,
    pub token: Uuid,
    pub channel: String,
    pub root: String,
    pub actor: String,
    /// `None` for a job admitted without a grant, which is always denied.
    pub scope_revision: Option<i64>,
    pub sandbox_revision: Option<i64>,
}

impl Holder {
    pub(crate) fn of(lease: &Lease) -> Self {
        Self {
            job: lease.id,
            token: lease.token,
            channel: lease.channel.clone(),
            root: lease.root.clone(),
            actor: lease.actor.clone(),
            scope_revision: lease.scope_revision,
            sandbox_revision: lease.sandbox_revision,
        }
    }

    fn request<'a>(
        &'a self,
        team: &'a str,
        generation: i64,
        action: Action,
        mode: Mode,
    ) -> Request<'a> {
        Request {
            team_id: team,
            generation,
            channel: &self.channel,
            root: &self.root,
            actor: &self.actor,
            run_id: self.job,
            token: self.token,
            // A missing grant never matches a live revision.
            scope_revision: self.scope_revision.unwrap_or(-1),
            action,
            mode,
            offered: self.sandbox_revision.unwrap_or(-1),
        }
    }
}

/// The live state a closed job's delivery is decided on, without I/O. Its
/// stage is the job's stored state, as [`LIVE`] reads it.
pub(crate) fn closed_live(mut live: Live) -> Live {
    // Only the worker's own ends deliver. A stop, an interruption or a job
    // that is still running holds no delivery.
    let closed_by_worker = matches!(live.stage.as_str(), "succeeded" | "failed" | "expired");
    live.token = closed_by_worker.then_some(CLOSED);
    live.leased = closed_by_worker;
    live.stage = if closed_by_worker { "send" } else { "closed" }.into();
    live
}

async fn read(tx: &mut sqlx::PgConnection, app: &App, job: Uuid) -> sqlx::Result<Option<Live>> {
    sqlx::query_as(LIVE)
        .bind(job)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_optional(&mut *tx)
        .await
}

async fn audit(
    tx: &mut sqlx::PgConnection,
    app: &App,
    request: &Request<'_>,
    decision: Decision,
    live: &Live,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation,reason,
            sandbox_mode,sandbox_revision)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(&app.config.team_id)
    .bind(request.actor)
    .bind(if decision.allowed {
        "access.allow"
    } else {
        "access.deny"
    })
    .bind(request.run_id)
    .bind(request.scope_revision)
    .bind(request.action.operation())
    .bind(decision.reason)
    .bind(request.mode.as_str())
    .bind(live.sandbox_revision)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn decide_and_audit(
    app: &App,
    holder: &Holder,
    action: Action,
    mode: Mode,
    closed: bool,
) -> sqlx::Result<Decision> {
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let mut request = holder.request(team, generation, action, mode);
    if closed {
        request.token = CLOSED;
    }
    let mut tx = app.db.begin().await?;
    let live = match read(&mut tx, app, holder.job).await? {
        Some(live) if closed => closed_live(live),
        Some(live) => live,
        None => Live::default(),
    };
    let decision = policy::decide(team, generation, &live, &request);
    audit(&mut tx, app, &request, decision, &live).await?;
    tx.commit().await?;
    Ok(decision)
}

/// Decide `action` for the job `holder` holds, and audit it. Denies with
/// `unavailable` when the policy cannot be read or recorded.
pub(crate) async fn check(app: &App, holder: &Holder, action: Action, mode: Mode) -> Decision {
    if holder.actor == app.config.bot_user_id {
        return Decision {
            allowed: false,
            reason: "audience",
        };
    }
    decide_and_audit(app, holder, action, mode, false)
        .await
        .unwrap_or(Decision {
            allowed: false,
            reason: "unavailable",
        })
}

/// Whether the closed job may post its result in its thread now. Asked after
/// the VM is torn down, before anything is posted.
pub(crate) async fn deliverable(app: &App, holder: &Holder) -> Decision {
    if holder.actor == app.config.bot_user_id {
        return Decision {
            allowed: false,
            reason: "audience",
        };
    }
    decide_and_audit(app, holder, Action::Deliver, Mode::Scratch, true)
        .await
        .unwrap_or(Decision {
            allowed: false,
            reason: "unavailable",
        })
}

/// The sandbox policy of one claimed Implementer job.
pub(crate) struct JobGate<'a> {
    pub app: &'a App,
    pub holder: &'a Holder,
}

#[async_trait]
impl Gate for JobGate<'_> {
    async fn allow(&self, action: Action) -> Decision {
        check(self.app, self.holder, action, Mode::Scratch).await
    }
}

#[async_trait]
impl Policy for JobGate<'_> {
    async fn open(&self, mode: Mode) -> Decision {
        check(self.app, self.holder, Action::Open, mode).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Live {
        Live {
            team_id: "T1".into(),
            generation: 1,
            channel: "C1".into(),
            root: "100.000001".into(),
            actor: "U2".into(),
            run_scope: 3,
            token: Some(Uuid::from_u128(7)),
            stage: "read".into(),
            leased: true,
            workspace_active: Some(true),
            channel_active: Some(true),
            channel_scope: Some(3),
            sandbox: Some(true),
            sandbox_revision: Some(5),
            opened_scope: Some(3),
            opened_sandbox: Some(5),
        }
    }

    fn holder() -> Holder {
        Holder {
            job: Uuid::from_u128(1),
            token: Uuid::from_u128(7),
            channel: "C1".into(),
            root: "100.000001".into(),
            actor: "U2".into(),
            scope_revision: Some(3),
            sandbox_revision: Some(5),
        }
    }

    fn decide(live: &Live, holder: &Holder, action: Action, mode: Mode) -> Decision {
        policy::decide("T1", 1, live, &holder.request("T1", 1, action, mode))
    }

    #[test]
    fn a_held_job_works_in_scratch_under_its_granted_revisions() {
        for action in [Action::Open, Action::Exec, Action::Edit, Action::Poll] {
            assert!(decide(&live(), &holder(), action, Mode::Scratch).allowed);
        }
        assert_eq!(
            decide(&live(), &holder(), Action::Exec, Mode::Repository).reason,
            "repository_unavailable"
        );
    }

    #[test]
    fn a_lost_lease_a_pause_or_a_changed_sandbox_denies() {
        let mut lost = live();
        lost.leased = false;
        assert_eq!(
            decide(&lost, &holder(), Action::Exec, Mode::Scratch).reason,
            "lease"
        );
        let mut paused = live();
        paused.channel_active = Some(false);
        assert_eq!(
            decide(&paused, &holder(), Action::Exec, Mode::Scratch).reason,
            "paused"
        );
        let mut off = live();
        off.sandbox = Some(false);
        assert_eq!(
            decide(&off, &holder(), Action::Exec, Mode::Scratch).reason,
            "sandbox_off"
        );
        let mut again = live();
        again.sandbox_revision = Some(6);
        assert_eq!(
            decide(&again, &holder(), Action::Open, Mode::Scratch).reason,
            "stale_sandbox"
        );
        let mut foreign = holder();
        foreign.actor = "U3".into();
        assert_eq!(
            decide(&live(), &foreign, Action::Exec, Mode::Scratch).reason,
            "audience"
        );
        let mut ungranted = holder();
        ungranted.scope_revision = None;
        assert!(!decide(&live(), &ungranted, Action::Exec, Mode::Scratch).allowed);
    }

    #[test]
    fn only_a_job_its_worker_closed_may_deliver() {
        let mut closed = holder();
        closed.token = CLOSED;
        for state in ["succeeded", "failed", "expired"] {
            let live = closed_live(Live {
                stage: state.into(),
                ..live()
            });
            assert!(
                decide(&live, &closed, Action::Deliver, Mode::Scratch).allowed,
                "{state}"
            );
        }
        for state in ["stopped", "interrupted", "working", "queued"] {
            let live = closed_live(Live {
                stage: state.into(),
                ..live()
            });
            assert_eq!(
                decide(&live, &closed, Action::Deliver, Mode::Scratch).reason,
                "lease",
                "{state}"
            );
        }
        // After teardown the channel's current state still decides.
        let mut off = live();
        off.sandbox = Some(false);
        off.stage = "succeeded".into();
        assert_eq!(
            decide(&closed_live(off), &closed, Action::Deliver, Mode::Scratch).reason,
            "sandbox_off"
        );
        let mut paused = live();
        paused.workspace_active = Some(false);
        paused.stage = "succeeded".into();
        assert_eq!(
            decide(
                &closed_live(paused),
                &closed,
                Action::Deliver,
                Mode::Scratch
            )
            .reason,
            "paused"
        );
    }
}
