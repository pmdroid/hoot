//! Who may open and use a sandbox, and whether its result may be delivered.
//!
//! Sandbox execution is its own channel permission with its own revision. It
//! is off by default and only a Hoot admin changes it. Quick Checks, Mockups,
//! repository reads and plugin grants never grant it, and nothing here reads
//! them. Previews have no setting yet, so they stay off.
//!
//! Every sandbox action and every delivery asks [`check`]. It reads the
//! run's current lease and the live channel and workspace state in one query,
//! decides with [`decide`], and audits the decision with the mode and the
//! sandbox revision. A decision that cannot be read or recorded denies.
//! Commands, source, results and credentials are never passed in, so none of
//! them can reach the audit log.
//!
//! Scratch authorization needs no repository provider, token exchange or
//! repository content: it reads PostgreSQL and nothing else. A request for a
//! repository also needs an independent authorization from the guarded broker.
//!
//! Opening a sandbox records the scope and sandbox revisions in
//! `sandbox_runs`. Later actions and delivery compare that record, not the
//! caller's word, with the live state, so they still work after the VM is
//! torn down, from a later delivery lease. Every saved change raises the
//! sandbox revision, so a disable and re-enable invalidates pending results.
//!
//! Local policy changes (pausing the channel or Hoot, turning the sandbox off,
//! a new scope) apply on the next check, because every check reads PostgreSQL.
//! Slack membership is checked by the caller through
//! [`crate::policy::verify_audience`], which reuses a successful answer for up
//! to 30 seconds within one lease, as docs/slack.md describes. This module
//! does not call Slack.
use crate::{App, Job};
use uuid::Uuid;

/// What a sandbox works on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    /// An empty workspace with no repository.
    Scratch,
    /// A named repository. Requires a separate host-authorized target.
    Repository,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scratch => "scratch",
            Self::Repository => "repository",
        }
    }
}

/// Whose lease a sandbox is bound to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lessee {
    /// A chat run's read lease in `queue_runs`. Opening records the run's
    /// revisions in `sandbox_runs`.
    Run,
    /// A background Implementer job's lease in `implementer_jobs`, while it
    /// is working (or blocked). The job's row already holds the scope and
    /// sandbox revisions it was admitted under, so opening records nothing.
    Implementer,
}

/// What the caller is about to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Start a sandbox for the run. Records the revisions it opened under.
    Open,
    /// Run a command in the run's sandbox.
    Exec,
    /// Write a file in the run's sandbox.
    Edit,
    /// Read, list or search files in the run's sandbox.
    Read,
    /// Read the output of a command that yielded.
    Poll,
    /// Fetch runtime metadata from an approved source for the run's sandbox,
    /// before its VM boots ([`super::runtimes`]). Never a URL or version in
    /// the audit row.
    Fetch,
    /// Post the run's sandbox result, reply, files and visuals together.
    Deliver,
}

impl Action {
    pub(crate) fn operation(self) -> &'static str {
        match self {
            Self::Open => "Sandbox.Open",
            Self::Exec => "Sandbox.Exec",
            Self::Edit => "Sandbox.Edit",
            Self::Read => "Sandbox.Read",
            Self::Poll => "Sandbox.Poll",
            Self::Fetch => "Sandbox.Fetch",
            Self::Deliver => "Sandbox.Deliver",
        }
    }

    /// Sandbox work happens while the run reads. Delivery may come from the
    /// same lease or from a later send lease.
    fn stage_allowed(self, stage: &str) -> bool {
        match self {
            Self::Deliver => matches!(stage, "read" | "send"),
            _ => stage == "read",
        }
    }
}

/// The channel's sandbox permission.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, sqlx::FromRow)]
pub struct Setting {
    pub enabled: bool,
    pub revision: i64,
}

/// One sandbox decision. `reason` is a fixed word, safe to log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Decision {
    pub allowed: bool,
    pub reason: &'static str,
}

impl Decision {
    fn deny(reason: &'static str) -> Self {
        Self {
            allowed: false,
            reason,
        }
    }
}

/// What the caller claims: the run and lease it holds, and what it wants.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    pub team_id: &'a str,
    pub generation: i64,
    pub channel: &'a str,
    pub root: &'a str,
    pub actor: &'a str,
    pub run_id: Uuid,
    pub token: Uuid,
    pub scope_revision: i64,
    pub action: Action,
    pub mode: Mode,
    /// Present only after a successful broker check. Never supplied by a tool.
    pub(crate) repository: Option<&'a super::seed::Target>,
    /// For [`Action::Open`], the sandbox revision the run was offered the
    /// sandbox under. Later actions use the revision recorded at open.
    pub offered: i64,
}

impl<'a> Request<'a> {
    /// A request for a claimed run. Scratch unless `mode` says otherwise.
    pub fn job(job: &'a Job, action: Action, mode: Mode, offered: i64) -> Self {
        Self {
            team_id: &job.team_id,
            generation: job.generation,
            channel: &job.channel,
            root: &job.root,
            actor: &job.actor,
            run_id: job.id,
            token: job.token,
            scope_revision: job.scope_revision,
            action,
            mode,
            repository: None,
            offered,
        }
    }
}

/// The live state of a run, its channel and workspace, read in one query.
#[derive(Clone, Debug, Default, sqlx::FromRow)]
pub struct Live {
    pub team_id: String,
    pub generation: i64,
    pub channel: String,
    pub root: String,
    pub actor: String,
    /// The scope revision the run was admitted under.
    pub run_scope: i64,
    /// The token, stage and lease still hold.
    pub token: Option<Uuid>,
    pub stage: String,
    pub leased: bool,
    pub workspace_active: Option<bool>,
    pub channel_active: Option<bool>,
    /// The channel's current scope revision.
    pub channel_scope: Option<i64>,
    pub sandbox: Option<bool>,
    pub sandbox_revision: Option<i64>,
    /// The revisions recorded when the run opened its sandbox.
    pub opened_scope: Option<i64>,
    pub opened_sandbox: Option<i64>,
}

/// The whole rule, without I/O. `team` and `generation` are the
/// installation's own.
pub fn decide(team: &str, generation: i64, live: &Live, r: &Request<'_>) -> Decision {
    if live.token != Some(r.token) || !live.leased || !r.action.stage_allowed(&live.stage) {
        return Decision::deny("lease");
    }
    if live.workspace_active != Some(true) || live.channel_active != Some(true) {
        return Decision::deny("paused");
    }
    if r.team_id != team
        || live.team_id != team
        || r.generation != generation
        || live.generation != generation
        || r.scope_revision != live.run_scope
        || live.channel_scope != Some(r.scope_revision)
    {
        return Decision::deny("stale_scope");
    }
    if r.channel != live.channel
        || r.root != live.root
        || r.actor != live.actor
        || !r.channel.starts_with('C')
        || r.root.is_empty()
        || r.actor.is_empty()
    {
        return Decision::deny("audience");
    }
    if (r.mode == Mode::Repository) != r.repository.is_some() {
        return Decision::deny("repository_unavailable");
    }
    if live.sandbox != Some(true) {
        return Decision::deny("sandbox_off");
    }
    let pinned = match r.action {
        Action::Open => Some(r.offered),
        _ => live.opened_sandbox,
    };
    match pinned {
        None => return Decision::deny("not_open"),
        Some(revision) if live.sandbox_revision != Some(revision) => {
            return Decision::deny("stale_sandbox");
        }
        Some(_) => {}
    }
    if r.action != Action::Open && live.opened_scope != Some(r.scope_revision) {
        return Decision::deny("stale_scope");
    }
    Decision {
        allowed: true,
        reason: r.mode.as_str(),
    }
}

/// The channel's sandbox permission. `None` for an unknown channel.
pub async fn setting(
    db: &sqlx::PgPool,
    team: &str,
    generation: i64,
    channel: &str,
) -> sqlx::Result<Option<Setting>> {
    sqlx::query_as(
        "SELECT sandbox AS enabled, sandbox_revision AS revision FROM channel_settings
         WHERE team_id=$1 AND generation=$2 AND channel=$3",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .fetch_optional(db)
    .await
}

pub(crate) async fn outbound_enabled(
    app: &App,
    channel: &str,
    revision: i64,
) -> sqlx::Result<bool> {
    Ok(crate::channels::network_snapshot(app, channel)
        .await?
        .is_some_and(|snapshot| snapshot.outbound_enabled(revision)))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NetworkRevision {
    pub workspace: i64,
    pub channel: i64,
}

#[derive(Default)]
pub(crate) struct Features {
    pub previews: Option<bool>,
    pub outbound: Option<bool>,
    pub network: Option<NetworkRevision>,
}

/// Who asks for a change. The caller resolves `admin` from the session.
pub struct Editor<'a> {
    pub actor: &'a str,
    pub admin: bool,
}

/// A change saved against the revision the editor saw.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub enabled: bool,
    pub revision: i64,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Refused {
    /// Only a Hoot admin changes the sandbox permission.
    NotAdmin,
    /// The revision is stale, or the channel is unknown.
    Conflict,
}

#[derive(Debug)]
pub enum ChangeError {
    Refused(Refused),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for ChangeError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// One optimistic change. The new state and its audit rows commit together.
/// A refused change is audited with a fixed reason and changes nothing.
pub async fn change(
    db: &sqlx::PgPool,
    team: &str,
    generation: i64,
    channel: &str,
    editor: Editor<'_>,
    change: Change,
) -> Result<Setting, ChangeError> {
    change_features(
        db,
        team,
        generation,
        channel,
        editor,
        change,
        Features::default(),
    )
    .await
}

pub(crate) async fn change_features(
    db: &sqlx::PgPool,
    team: &str,
    generation: i64,
    channel: &str,
    editor: Editor<'_>,
    change: Change,
    features: Features,
) -> Result<Setting, ChangeError> {
    if !editor.admin {
        refuse(db, team, editor.actor, "not_admin").await?;
        return Err(ChangeError::Refused(Refused::NotAdmin));
    }
    let mut tx = db.begin().await?;
    let granting = change.enabled && features.outbound == Some(true);
    let channel_revision = if granting {
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT network_revision FROM workspace WHERE team_id=$1 AND generation=$2 FOR SHARE",
        )
        .bind(team)
        .bind(generation)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(network) = features.network.filter(|n| Some(n.workspace) == current) else {
            drop(tx);
            refuse(db, team, editor.actor, "stale_revision").await?;
            return Err(ChangeError::Refused(Refused::Conflict));
        };
        Some(network.channel)
    } else {
        None
    };
    let Some((enabled, revision, behavior)) = sqlx::query_as::<_, (bool, i64, i64)>(
        "UPDATE channel_settings SET sandbox=$4, sandbox_previews=$4 AND COALESCE($6,sandbox_previews),
            sandbox_outbound=$4 AND COALESCE($7,sandbox_outbound), sandbox_revision=sandbox_revision+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND sandbox_revision=$5
           AND ($8::bigint IS NULL OR network_revision=$8)
         RETURNING sandbox, sandbox_revision, behavior_revision",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(change.enabled)
    .bind(change.revision)
    .bind(features.previews)
    .bind(features.outbound)
    .bind(channel_revision)
    .fetch_optional(&mut *tx)
    .await?
    else {
        drop(tx);
        refuse(db, team, editor.actor, "stale_revision").await?;
        return Err(ChangeError::Refused(Refused::Conflict));
    };
    sqlx::query(
        "INSERT INTO channel_behavior_audit(team_id,generation,channel,actor,revision,changed_fields)
         VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(editor.actor)
    .bind(behavior)
    .bind({
        let mut fields = vec![if enabled { "sandbox_on" } else { "sandbox_off" }];
        if let Some(value) = features.previews {
            fields.push(if enabled && value { "sandbox_previews_on" } else { "sandbox_previews_off" });
        }
        if let Some(value) = features.outbound {
            fields.push(if enabled && value { "sandbox_outbound_on" } else { "sandbox_outbound_off" });
        }
        fields
    })
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,operation,reason,sandbox_revision)
         VALUES ($1,$2,$3,'Sandbox.Configure','admin',$4)",
    )
    .bind(team)
    .bind(editor.actor)
    .bind(if enabled {
        "channel.sandbox.on"
    } else {
        "channel.sandbox.off"
    })
    .bind(revision)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Setting { enabled, revision })
}

async fn refuse(db: &sqlx::PgPool, team: &str, actor: &str, reason: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,operation,reason)
         VALUES ($1,$2,'access.deny','Sandbox.Configure',$3)",
    )
    .bind(team)
    .bind(actor)
    .bind(reason)
    .execute(db)
    .await?;
    Ok(())
}

/// The live state of an Implementer job, its channel and workspace, in the
/// shape [`decide`] reads. A job's stage is `read` while it holds its lease
/// (working or blocked), otherwise its stored state; its lease also ends at
/// its deadline. The revisions it was admitted under stand in for those a
/// chat run records at open. `$1` is the job, `$2` and `$3` the
/// installation.
pub(crate) const IMPLEMENTER_LIVE: &str =
    "SELECT j.team_id, j.generation, j.channel, j.root, j.actor,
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

/// Read the live state for `run` and share-lock the run's row, so a
/// concurrent lease handoff cannot slip between the read and the decision.
/// `None` when the run does not exist.
async fn live(db: &mut sqlx::PgConnection, run: Uuid) -> sqlx::Result<Option<Live>> {
    sqlx::query_as(
        "SELECT r.team_id, r.generation, r.channel, r.root, r.actor,
                r.scope_revision AS run_scope, r.token, r.stage,
                COALESCE(r.lease_until > clock_timestamp() AND r.expires_at > clock_timestamp(), false) AS leased,
                w.active AS workspace_active, c.active AS channel_active,
                c.scope_revision AS channel_scope, c.sandbox, c.sandbox_revision,
                s.scope_revision AS opened_scope, s.sandbox_revision AS opened_sandbox
         FROM queue_runs r
         LEFT JOIN workspace w ON (w.team_id,w.generation)=(r.team_id,r.generation)
         LEFT JOIN channel_settings c ON (c.team_id,c.generation,c.channel)=(r.team_id,r.generation,r.channel)
         LEFT JOIN sandbox_runs s ON s.run_id=r.id
         WHERE r.id=$1
         FOR SHARE OF r",
    )
    .bind(run)
    .fetch_optional(db)
    .await
}

/// The live state for `run` under `lessee`, share-locking its row. An
/// Implementer job is read only within this installation.
pub(crate) async fn live_for(
    db: &mut sqlx::PgConnection,
    lessee: Lessee,
    team: &str,
    generation: i64,
    run: Uuid,
) -> sqlx::Result<Option<Live>> {
    match lessee {
        Lessee::Run => live(db, run).await,
        Lessee::Implementer => {
            sqlx::query_as(IMPLEMENTER_LIVE)
                .bind(run)
                .bind(team)
                .bind(generation)
                .fetch_optional(db)
                .await
        }
    }
}

/// Audit one decision with the mode and the live sandbox revision. Never a
/// command, a path or a result.
pub(crate) async fn audit(
    db: &mut sqlx::PgConnection,
    team: &str,
    request: &Request<'_>,
    decision: Decision,
    sandbox_revision: Option<i64>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation,reason,
            sandbox_mode,sandbox_revision)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(team)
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
    .bind(sandbox_revision)
    .execute(db)
    .await?;
    Ok(())
}

/// [`decide`] for `lessee`. An Implementer job opens only under the sandbox
/// revision it was admitted with.
fn decide_for(
    lessee: Lessee,
    team: &str,
    generation: i64,
    live: &Live,
    r: &Request<'_>,
) -> Decision {
    let decision = decide(team, generation, live, r);
    if decision.allowed
        && lessee == Lessee::Implementer
        && r.action == Action::Open
        && live.opened_sandbox != Some(r.offered)
    {
        return Decision::deny("stale_sandbox");
    }
    decision
}

/// Decide, record an opened sandbox and audit, in one transaction.
async fn decide_and_record(
    db: &sqlx::PgPool,
    lessee: Lessee,
    team: &str,
    generation: i64,
    request: &Request<'_>,
) -> sqlx::Result<Decision> {
    let mut tx = db.begin().await?;
    let live = live_for(&mut tx, lessee, team, generation, request.run_id)
        .await?
        .unwrap_or_default();
    let mut decision = decide_for(lessee, team, generation, &live, request);
    if decision.allowed && request.action == Action::Open && lessee == Lessee::Run {
        let recorded = sqlx::query(
            "INSERT INTO sandbox_runs(run_id,team_id,generation,channel,root,actor,mode,
                scope_revision,sandbox_revision,repository_target)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
             ON CONFLICT (run_id) DO UPDATE SET mode=excluded.mode,
               repository_target=excluded.repository_target,
               earlier_targets=CASE
                 WHEN sandbox_runs.repository_target IS NULL
                   OR sandbox_runs.repository_target IS NOT DISTINCT FROM excluded.repository_target
                 THEN sandbox_runs.earlier_targets
                 ELSE sandbox_runs.earlier_targets || jsonb_build_array(sandbox_runs.repository_target)
               END
             WHERE sandbox_runs.scope_revision=excluded.scope_revision
               AND sandbox_runs.sandbox_revision=excluded.sandbox_revision",
        )
        .bind(request.run_id)
        .bind(request.team_id)
        .bind(request.generation)
        .bind(request.channel)
        .bind(request.root)
        .bind(request.actor)
        .bind(request.mode.as_str())
        .bind(request.scope_revision)
        .bind(request.offered)
        .bind(request.repository.map(sqlx::types::Json))
        .execute(&mut *tx)
        .await?;
        if recorded.rows_affected() == 0 {
            decision = Decision::deny("stale_sandbox");
        }
    }
    audit(&mut tx, team, request, decision, live.sandbox_revision).await?;
    tx.commit().await?;
    Ok(decision)
}

/// Whether `request` may go ahead. Checks the run's current lease and the
/// live channel, workspace and sandbox state, and audits the decision. If
/// the policy cannot be read or the decision cannot be recorded, it denies
/// with `unavailable`.
pub async fn check(app: &App, request: &Request<'_>) -> Decision {
    check_for(app, Lessee::Run, request).await
}

/// [`check`] for a sandbox bound to `lessee`'s lease.
pub async fn check_for(app: &App, lessee: Lessee, request: &Request<'_>) -> Decision {
    if request.actor == app.config.bot_user_id {
        return Decision::deny("audience");
    }
    decide_and_record(
        &app.db,
        lessee,
        &app.config.team_id,
        app.config.generation,
        request,
    )
    .await
    .unwrap_or_else(|_| Decision::deny("unavailable"))
}

/// [`check`] without the audit row, for a watchdog that rechecks a running
/// operation every few seconds. Actions and delivery still use [`check`]. If
/// the policy cannot be read, it denies with `unavailable`.
pub async fn peek(app: &App, request: &Request<'_>) -> Decision {
    peek_for(app, Lessee::Run, request).await
}

/// [`peek`] for a sandbox bound to `lessee`'s lease.
pub async fn peek_for(app: &App, lessee: Lessee, request: &Request<'_>) -> Decision {
    if request.actor == app.config.bot_user_id {
        return Decision::deny("audience");
    }
    let (team, generation) = (&app.config.team_id, app.config.generation);
    let read = async {
        let mut db = app.db.acquire().await?;
        live_for(&mut db, lessee, team, generation, request.run_id).await
    };
    match read.await {
        Ok(live) => decide_for(lessee, team, generation, &live.unwrap_or_default(), request),
        Err(_) => Decision::deny("unavailable"),
    }
}

/// Whether `run` ever opened a sandbox, so its delivery must be rechecked.
pub async fn opened(db: &sqlx::PgPool, run: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sandbox_runs WHERE run_id=$1)")
        .bind(run)
        .fetch_one(db)
        .await
}

/// Open a sandbox for a claimed run, offered under sandbox revision
/// `offered`.
pub async fn open(app: &App, job: &Job, mode: Mode, offered: i64) -> Decision {
    check(app, &Request::job(job, Action::Open, mode, offered)).await
}

/// A broker refusal cannot create a sandbox_runs row, even if the
/// channel's sandbox permission is enabled.
pub(super) async fn deny_repository(
    app: &App,
    request: &Request<'_>,
    reason: &'static str,
) -> Decision {
    let denial = Decision::deny(reason);
    if let Ok(mut db) = app.db.acquire().await {
        let _ = audit(
            &mut db,
            &app.config.team_id,
            request,
            denial,
            Some(request.offered),
        )
        .await;
    }
    denial
}

/// The authorized repository survives teardown. Scratch has no target.
pub async fn repository_target(
    db: &sqlx::PgPool,
    run: Uuid,
) -> sqlx::Result<Option<super::seed::Target>> {
    let target: Option<sqlx::types::Json<super::seed::Target>> = sqlx::query_scalar(
        "SELECT repository_target FROM sandbox_runs WHERE run_id=$1 AND mode='repository'",
    )
    .bind(run)
    .fetch_optional(db)
    .await?;
    Ok(target.map(|json| json.0))
}

pub(crate) async fn repositories_readable(app: &App, job: &Job) -> bool {
    use super::seed::Provider;
    type Targets = sqlx::types::Json<Vec<super::seed::Target>>;
    let Ok(targets) = sqlx::query_scalar::<_, Targets>(
        "SELECT CASE WHEN repository_target IS NULL THEN earlier_targets
                ELSE earlier_targets || jsonb_build_array(repository_target) END
         FROM sandbox_runs WHERE run_id=$1",
    )
    .bind(job.id)
    .fetch_optional(&app.db)
    .await
    else {
        return false;
    };
    let targets = targets.map(|json| json.0).unwrap_or_default();
    if targets.is_empty() {
        return true;
    }
    let Some(provider) = crate::repositories::SeedProvider::new(app, job).await else {
        return false;
    };
    for target in &targets {
        if provider.check(target).await.is_err() {
            return false;
        }
    }
    true
}

/// Check a later action or a delivery for a claimed run against the
/// revisions recorded when its sandbox opened.
pub async fn recheck(app: &App, job: &Job, action: Action) -> Decision {
    debug_assert!(action != Action::Open, "use open");
    let Ok(target) = repository_target(&app.db, job.id).await else {
        return Decision::deny("unavailable");
    };
    let mut request = Request::job(job, action, Mode::Scratch, 0);
    if let Some(target) = &target {
        request.mode = Mode::Repository;
        request.repository = Some(target);
    }
    if action == Action::Deliver && !Box::pin(repositories_readable(app, job)).await {
        return deny_repository(app, &request, "repository_access_changed").await;
    }
    check(app, &request).await
}

#[cfg(test)]
pub(super) mod db_tests;
#[cfg(test)]
mod tests;
