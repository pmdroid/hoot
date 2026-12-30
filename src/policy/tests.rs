//! Offline checks of the grant rules. `src/pilot/grants.rs` covers the same
//! rules against PostgreSQL, the migration and two replicas.
use super::*;
use crate::{Stage, fixtures};
use serde_json::json;

/// [`fixtures::granted`] plus a read grant for `signals`, a source that no
/// legacy column describes. It is approved unless pending.
fn granted(w: Workspace) -> Workspace {
    let mut w = fixtures::granted(w);
    let approved = !w.pending_sources.iter().any(|p| p == "signals");
    w.grants.0.push(Grant {
        plugin: "signals".into(),
        connection: "shared".into(),
        operation: Access::Read,
        resource: json!({"site": "eu"}),
        capabilities: vec!["signals".into()],
        revision: 1,
        approved,
    });
    w
}

/// The same channel with `signals` disconnected.
fn without_signals(mut w: Workspace) -> Workspace {
    w.grants.0.retain(|g| g.plugin != "signals");
    w
}

fn channel(channel: &str, scope_revision: i64) -> Workspace {
    granted(Workspace {
        team_id: "T1".into(),
        generation: 1,
        active: true,
        channel: channel.into(),
        scope_revision,
        model_revision: 1,
        model: "google/flash".into(),
        tools: true,
        org: "acme".into(),
        project: "checkout".into(),
        project_id: "42".into(),
        environment: "production".into(),
        revision: 1,
        linear_scope: "workspace".into(),
        linear_oauth: true,
        linear_writes: false,
        reply_mode: "mentions".into(),
        new_channel_mode: "mentions".into(),
        new_channel_mode_locked: false,
        new_channel_writes: "ask".into(),
        pending_sources: vec![],
        grants: Default::default(),
    })
}

/// A run admitted in `w`, keeping the grants approved at admission.
fn run(w: &Workspace) -> Job {
    Job {
        mention: true,
        deadline: chrono::Utc::now() + chrono::Duration::seconds(90),
        watch_parent: None,
        proposal: None,
        edit_of: None,
        part_id: None,
        slack_parts: None,
        scheduled: false,
        mcp_ticket: None,
        choice_resume: None,
        paused: Default::default(),
        engaged: Default::default(),
        quiet: Default::default(),
        acted: Default::default(),
        repository_job: None,
        claim_ms: 0,
        delay_ms: 0,
        claimed: None,
        audience: Default::default(),
        recalled: Default::default(),
        exchange: Default::default(),
        metrics: Default::default(),
        transcript: Default::default(),
        id: Uuid::nil(),
        token: Uuid::nil(),
        team_id: w.team_id.clone(),
        generation: w.generation,
        channel: w.channel.clone(),
        root: "1.0".into(),
        actor: "U1".into(),
        ts: "1.0".into(),
        text: "Any errors?".into(),
        scope_revision: w.scope_revision,
        model_revision: 1,
        model: w.model.clone(),
        tools: true,
        org: w.org.clone(),
        project: w.project.clone(),
        project_id: w.project_id.clone(),
        environment: w.environment.clone(),
        stage: Stage::Read,
        answer: None,
        attempts: 1,
        grants: Some(sqlx::types::Json(w.approved().cloned().collect())),
    }
}

fn reason(w: &Workspace, r: &Request<'_>) -> &'static str {
    let d = TeamPolicy.decide(w, r);
    assert_eq!(d.allowed, d.reason == "shared_channel");
    d.reason
}

fn read(w: &Workspace, job: &Job, plugin: &str) -> &'static str {
    reason(w, &Request::plugin(job, plugin, Access::Read))
}

#[test]
fn approved_grants_allow_their_plugin_and_operation_only() {
    let w = channel("C1", 1);
    let job = run(&w);
    for plugin in ["sentry", "linear", "signals"] {
        assert_eq!(read(&w, &job, plugin), "shared_channel", "{plugin}");
    }
    // Not connected, an unnamed plugin, or a write without a write grant.
    assert_eq!(read(&w, &job, "github"), "target");
    assert_eq!(read(&w, &job, ""), "target");
    let write = Request::plugin(&job, "linear", Access::Write);
    assert_eq!(reason(&w, &write), "target");
    assert_eq!(
        reason(&w, &Request::job(&job, Operation::Deliver)),
        "shared_channel"
    );
}

#[test]
fn a_new_plugin_works_from_its_grant_alone() {
    // No migration, enum or provider switch knows this plugin.
    let mut w = channel("C1", 1);
    w.grants.0.push(Grant {
        plugin: "fixture".into(),
        connection: "shared".into(),
        operation: Access::Read,
        resource: json!({"region": "eu"}),
        capabilities: vec!["fixture".into()],
        revision: 3,
        approved: true,
    });
    let job = run(&w);
    assert_eq!(read(&w, &job, "fixture"), "shared_channel");
    assert!(w.capable("fixture", "fixture") && !w.capable("signals", "fixture"));

    // Saved but not approved: neither allowed nor offered.
    let mut pending = w.clone();
    pending.grants.0.last_mut().unwrap().approved = false;
    let job = run(&pending);
    assert_eq!(read(&pending, &job, "fixture"), "target");
    assert!(!pending.capable("fixture", "fixture"));
}

#[test]
fn channels_never_share_grants_or_runs() {
    let c1 = channel("C1", 1);
    let c2 = without_signals(channel("C2", 2));
    // A C1 run checked against C2's live grants is outside its audience and scope.
    let job = run(&c1);
    assert_eq!(read(&c2, &job, "signals"), "stale_scope");
    let mut moved = run(&c1);
    moved.scope_revision = 2;
    assert_eq!(read(&c2, &moved, "signals"), "audience");
    // C2's own run cannot use Signals, which only C1 approved.
    assert_eq!(read(&c2, &run(&c2), "signals"), "target");
}

#[test]
fn revocation_and_changed_grants_stop_admitted_runs() {
    let w = channel("C1", 1);
    let job = run(&w);

    let revoked = without_signals(w.clone());
    // Every operation of the run is denied, not just Signals reads.
    assert_eq!(read(&revoked, &job, "signals"), "target");
    assert_eq!(read(&revoked, &job, "sentry"), "target");
    assert_eq!(
        reason(&revoked, &Request::job(&job, Operation::Deliver)),
        "target"
    );

    let mut unshared = w.clone();
    unshared.pending_sources = vec!["signals".into()];
    assert_eq!(read(&granted(unshared), &job, "signals"), "target");

    // Another project, or a rotated credential, is a different grant.
    let mut moved = w.clone();
    moved.project_id = "99".into();
    assert_eq!(read(&granted(moved), &job, "sentry"), "target");
    let mut rotated = w.clone();
    rotated.grants.0[0].revision += 1;
    assert_eq!(read(&rotated, &job, "linear"), "target");
}

#[test]
fn grants_approved_after_admission_never_widen_a_run() {
    let w = channel("C1", 1);
    let job = run(&w);
    let mut wider = w.clone();
    wider.linear_writes = true;
    let mut wider = granted(wider);
    // A connection approved for another plugin after admission.
    let mut added = wider.grants.0[0].clone();
    added.plugin = "app_fixture".into();
    wider.grants.0.push(added);
    assert_eq!(read(&wider, &job, "linear"), "shared_channel");
    let write = Request::plugin(&job, "linear", Access::Write);
    assert_eq!(reason(&wider, &write), "target");
    assert_eq!(read(&wider, &job, "app_fixture"), "target");
    // A run is never widened by a forged snapshot either: grants it names
    // must be live and approved.
    let mut forged = run(&w);
    forged
        .grants
        .as_mut()
        .unwrap()
        .0
        .push(wider.grant("app_fixture", Access::Read).unwrap().clone());
    assert_eq!(read(&w, &forged, "app_fixture"), "target");
}

#[test]
fn stale_jobs_and_missing_snapshots_are_denied() {
    let w = channel("C1", 1);
    let mut stale = run(&w);
    stale.scope_revision = 0;
    assert_eq!(read(&w, &stale, "sentry"), "stale_scope");
    let mut legacy = run(&w);
    legacy.grants = None;
    assert_eq!(read(&w, &legacy, "sentry"), "stale_scope");
    assert_eq!(
        reason(&w, &Request::job(&legacy, Operation::History)),
        "stale_scope"
    );

    // An active channel without a plugin still supports host operations.
    let mut none = w.clone();
    none.grants.0.iter_mut().for_each(|g| g.approved = false);
    let job = run(&none);
    assert_eq!(
        reason(&none, &Request::job(&job, Operation::Deliver)),
        "shared_channel"
    );
    assert_eq!(read(&none, &job, "github"), "target");
}

#[test]
fn actor_thread_audience_and_pause_checks_still_apply() {
    let w = channel("C1", 1);
    let mut job = run(&w);
    job.actor.clear();
    assert_eq!(read(&w, &job, "sentry"), "audience");
    let mut job = run(&w);
    job.root.clear();
    assert_eq!(read(&w, &job, "sentry"), "audience");
    let mut paused = w.clone();
    paused.active = false;
    assert_eq!(read(&paused, &run(&w), "sentry"), "paused");
    // Activation is decided before the new scope's grants exist.
    let activation = Request::activation(&w, "U1", "C9");
    assert_eq!(reason(&w, &activation), "shared_channel");
}

#[test]
fn legacy_columns_are_visible_only_with_an_approved_grant() {
    let mut w = channel("C1", 1);
    w.linear_writes = true;
    let w = granted(w).for_channel();
    assert!(w.project_id.is_empty() && w.org.is_empty());
    // No provider uses the legacy paired Linear slot any more, so its
    // columns never reach a channel snapshot, even with old rows set.
    assert!(w.linear_scope.is_empty() && !w.linear_oauth && !w.linear_writes);
}
