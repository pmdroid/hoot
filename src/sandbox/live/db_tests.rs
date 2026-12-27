//! `sandbox_start` and the shell on lease-bound VMs from the QEMU supervisor,
//! against PostgreSQL and the fake QEMU that serves the real guest daemon.
use super::*;
use crate::sandbox::lease::Qemu;
use crate::sandbox::policy::{self, Change, Editor};
use crate::sandbox::qualify;
use crate::sandbox::shell::{ShellArgs, ShellOutputArgs, ShellState};
use crate::sandbox::testing::{empty, fixture, manager};
use crate::sandbox::tools::{JobPolicy, Key, Sandboxes, StartOutcome, StopOutcome, Thread};
use crate::{Event, Job, fixtures, queue};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

mod network;

const TIMING: Timing = Timing {
    tick: Duration::from_millis(20),
    lifetime: Duration::from_secs(60),
};

async fn revision(app: &App) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT sandbox_revision FROM channel_settings WHERE team_id='T1' AND channel='C1'",
    )
    .fetch_one(&app.db)
    .await?)
}

async fn toggle(app: &App, enabled: bool) -> Result<i64> {
    let editor = Editor {
        actor: "UADMIN",
        admin: true,
    };
    let change = Change {
        enabled,
        revision: revision(app).await?,
    };
    policy::change(&app.db, "T1", 1, "C1", editor, change)
        .await
        .map(|s| s.revision)
        .map_err(|e| anyhow::anyhow!("{e:?}"))
}

async fn vm_state(app: &App, vm: &str) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT state FROM sandbox_vms WHERE vm_id=$1")
            .bind(Uuid::parse_str(vm)?)
            .fetch_one(&app.db)
            .await?,
    )
}

async fn claimed(app: &App, root: &str) -> Result<Job> {
    let event = Event {
        team_id: "T1".into(),
        event_id: format!("E{root}"),
        actor: "U1".into(),
        channel: "C1".into(),
        root: root.into(),
        ts: root.into(),
        text: "Add these numbers in the sandbox".into(),
        mention: true,
    };
    assert!(queue::admit(app, &event).await?);
    Ok(queue::claim(app).await?.expect("a read"))
}

async fn shell(
    open: &crate::sandbox::tools::Open,
    gate: &JobPolicy<'_>,
    job: &Job,
    command: &str,
    background: bool,
) -> Value {
    open.processes
        .shell(
            &open.session,
            gate,
            &job.id.to_string(),
            OperationId::new(format!("live-{}", Uuid::new_v4().simple())).unwrap(),
            &ShellArgs {
                command: command.into(),
                workdir: None,
                background: Some(background),
                timeout: Some(30),
            },
            Duration::from_secs(60),
            std::future::pending(),
        )
        .await
        .to_json()
}

async fn enabled(db: sqlx::PgPool) -> Result<App> {
    let app = fixtures::app(db).await;
    sqlx::query(
        "UPDATE workspace SET active=true, reply_mode='threads', channel='C1',
            model='google/flash', tools=true WHERE team_id='T1'",
    )
    .execute(&app.db)
    .await?;
    fixtures::activate_channel(&app).await;
    toggle(&app, true).await?;
    Ok(app)
}

/// A turn starts a sandbox through the tools, runs Python in its leased
/// guest and stops it; the next turn loses the sandbox when it is turned off,
/// and its guest is torn down before the next call reaches it.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn sandbox_start_runs_commands_in_a_lease_bound_guest(db: sqlx::PgPool) -> Result<()> {
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let app = enabled(db).await?;
    let (qemu, _) = Qemu::start(&app, manager(&fixture)).await?;
    let runtimes = BTreeMap::from([("python".to_owned(), "3".to_owned())]);
    let sandboxes = Sandboxes::with(Arc::new(Live::new(app.clone(), qemu, TIMING, runtimes)));

    // Start, run, stop.
    let job = claimed(&app, "960.000001").await?;
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    // A missing disk must never silently turn resume into a fresh start.
    assert!(matches!(
        sandboxes.resume(&gate).await,
        StartOutcome::Refused("no_saved_workspace")
    ));
    let boots: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox_vms")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(boots, 0);
    let open = match sandboxes
        .start(&gate, Key::of(&job), thread, &json!({}))
        .await
    {
        StartOutcome::Started { open, already } => {
            assert!(!already);
            open
        }
        other => panic!("not started: {}", other.to_json()),
    };
    assert_eq!(open.runtimes.get("python").map(String::as_str), Some("3"));
    let vm = open_vm(&sandboxes, &app).await?;
    assert_eq!(vm_state(&app, &vm).await?, "running");
    let sum = shell(&open, &gate, &job, "python3 -B -c 'print(2 + 3)'", false).await;
    assert_eq!(sum["state"], "completed", "{sum}");
    assert_eq!(
        sum["stdout"]["text"].as_str().map(str::trim),
        Some("5"),
        "{sum}"
    );
    assert_eq!(sandboxes.stop(Key::of(&job)).await, StopOutcome::Stopped);
    assert_eq!(vm_state(&app, &vm).await?, "stopped");
    assert!(empty(&fixture.base.0));
    assert!(empty(&fixture.cgroups.0));

    // Another turn, in another thread: the sandbox is turned off while its
    // guest is up.
    let job = claimed(&app, "961.000001").await?;
    assert_eq!(job.root, "961.000001");
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    let open = match sandboxes
        .start(&gate, Key::of(&job), thread, &json!({}))
        .await
    {
        StartOutcome::Started { open, .. } => open,
        other => panic!("not started: {}", other.to_json()),
    };
    let vm = open_vm(&sandboxes, &app).await?;
    toggle(&app, false).await?;
    let refused = shell(&open, &gate, &job, "echo late", false).await;
    assert_ne!(refused["state"], "completed", "{refused}");
    assert!(!refused.to_string().contains("late\\n"), "{refused}");
    // The watchdog stops the idle guest within a few ticks.
    let mut state = String::new();
    for _ in 0..100 {
        state = vm_state(&app, &vm).await?;
        if state == "stopped" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state, "stopped");
    assert!(empty(&fixture.base.0));
    // Stopping afterwards is harmless.
    sandboxes.finish(job.id).await;
    Ok(())
}

/// A shared workspace stops after three idle minutes. A command still running
/// in it is work, even while nothing reads its output.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL and qemu-utils"]
async fn a_running_command_keeps_a_quiet_workspace_up(db: sqlx::PgPool) -> Result<()> {
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let app = enabled(db).await?;
    let disks = crate::sandbox::testing::Dir::new("disks");
    let store = crate::sandbox::volumes::Store {
        base: disks.0.clone(),
        qemu_img: "qemu-img".into(),
        image: "image-a".into(),
        size: 4 << 20,
        budget: 4 << 20,
        host: lease::this_host(),
        db: app.db.clone(),
    };
    let (qemu, _) = Qemu::with_store(&app, manager(&fixture), Some(store)).await?;
    let sandboxes = Sandboxes::with(Arc::new(Live::new(
        app.clone(),
        qemu,
        TIMING,
        BTreeMap::new(),
    )));
    let mut job = claimed(&app, "964.000001").await?;
    job.text = "[share workspace] build it".into();
    sqlx::query("UPDATE queue_runs SET text=$2 WHERE id=$1")
        .bind(job.id)
        .bind(&job.text)
        .execute(&app.db)
        .await?;
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    let open = match sandboxes
        .start(&gate, Key::of(&job), thread, &json!({}))
        .await
    {
        StartOutcome::Started { open, .. } => open,
        other => panic!("not started: {}", other.to_json()),
    };
    let vm = open_vm(&sandboxes, &app).await?;
    let started = shell(&open, &gate, &job, "sleep 30", true).await;
    assert_eq!(started["state"], "running", "{started}");
    let quiet = "UPDATE sandbox_volumes SET last_activity=clock_timestamp()-interval '178 seconds'";
    sqlx::query(quiet).execute(&app.db).await?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(vm_state(&app, &vm).await?, "running");

    let stop = crate::sandbox::shell::ShellStopArgs {
        process_id: started["process_id"].as_str().unwrap().into(),
    };
    open.processes
        .stop(&open.session, &gate, &job.id.to_string(), &stop)
        .await;
    sqlx::query(quiet).execute(&app.db).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while vm_state(&app, &vm).await? != "stopped" {
            tokio::time::sleep(TIMING.tick).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    sandboxes.finish(job.id).await;
    Ok(())
}

/// Losing the lease must tear down a background command even when no more
/// tools are called. The fake QEMU cannot bind TCP under Landlock. On a
/// qualification host, wait for a real server to bind before losing the lease.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_lost_lease_stops_the_background_server(db: sqlx::PgPool) -> Result<()> {
    let fixture = if qualify::on_kvm() {
        None
    } else {
        let Some(fake) = fixture("ok") else {
            return Ok(());
        };
        Some(fake)
    };
    let host = fixture
        .as_ref()
        .map(manager)
        .unwrap_or_else(qualify::kvm_manager);
    let app = enabled(db).await?;
    let (qemu, _) = Qemu::start(&app, host.clone()).await?;
    let sandboxes = Sandboxes::with(Arc::new(Live::new(
        app.clone(),
        qemu,
        TIMING,
        BTreeMap::new(),
    )));
    let job = claimed(&app, "963.000001").await?;
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    let open = match sandboxes
        .start(&gate, Key::of(&job), thread, &json!({}))
        .await
    {
        StartOutcome::Started { open, .. } => open,
        other => panic!("not started: {}", other.to_json()),
    };
    let vm = open_vm(&sandboxes, &app).await?;
    let (command, ready) = if fixture.is_some() {
        (
            "echo ready; while test -d \"$PWD\"; do sleep 0.1; done",
            "ready",
        )
    } else {
        (
            "exec python3 -u -m http.server 3000 --bind 127.0.0.1",
            "Serving HTTP",
        )
    };
    let started = shell(&open, &gate, &job, command, true).await;
    assert_eq!(started["state"], "running", "{started}");
    let read = ShellOutputArgs {
        process_id: started["process_id"].as_str().unwrap().into(),
        wait_ms: Some(5000),
        cursor: None,
    };
    let output = open
        .processes
        .output(
            &open.session,
            &gate,
            &job.id.to_string(),
            &read,
            Duration::from_secs(10),
            std::future::pending(),
        )
        .await;
    assert_eq!(output.state, ShellState::Running, "{output:?}");
    assert!(output.stdout.text.contains(ready), "{output:?}");

    sqlx::query("UPDATE queue_runs SET token=gen_random_uuid() WHERE id=$1")
        .bind(job.id)
        .execute(&app.db)
        .await?;
    tokio::time::timeout(Duration::from_secs(15), async {
        while vm_state(&app, &vm).await? != "stopped" {
            tokio::time::sleep(TIMING.tick).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert!(host.held()?.is_empty());
    assert_eq!(sandboxes.finish(job.id).await, 0);
    assert!(open.processes.is_closed());
    Ok(())
}

/// A start with no claimed job behind it, or for another job, boots nothing.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_start_without_its_claimed_job_boots_nothing(db: sqlx::PgPool) -> Result<()> {
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let app = fixtures::app(db).await;
    fixtures::activate_channel(&app).await;
    let (qemu, _) = Qemu::start(&app, manager(&fixture)).await?;
    let live = Live::new(app.clone(), qemu, TIMING, BTreeMap::new());
    let job = crate::fixtures::job("962.000001");
    let start = Start {
        require_saved: false,
        run: job.id,
        token: job.token,
        channel: job.channel.clone(),
        thread: job.root.clone(),
        target: Target::Scratch,
        tools: vec![],
        repository: None,
        disk: Uuid::new_v4(),
    };
    assert!(live.start(&start, None).await.is_err());
    let mut other = start.clone();
    other.run = Uuid::new_v4();
    let owner = Owner::Run {
        job: &job,
        offered: 0,
    };
    assert!(live.start(&other, Some(owner)).await.is_err());
    // An unclaimed job is refused by the lease before anything boots.
    assert!(live.start(&start, Some(owner)).await.is_err());
    assert!(empty(&fixture.base.0));
    let vms: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox_vms")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(vms, 0);
    // Stopping a VM this host never started is harmless.
    live.stop("not-a-vm").await?;
    Ok(())
}

/// The one VM this host holds, by its row in `sandbox_vms`.
async fn open_vm(_: &Sandboxes, app: &App) -> Result<String> {
    let vm: Uuid = sqlx::query_scalar(
        "SELECT vm_id FROM sandbox_vms WHERE state IN ('starting','running') ORDER BY started_at DESC LIMIT 1",
    )
    .fetch_one(&app.db)
    .await?;
    Ok(vm.to_string())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_repository_without_its_own_grant_never_boots_or_falls_back(
    db: sqlx::PgPool,
) -> Result<()> {
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let app = enabled(db).await?;
    sqlx::query("UPDATE channel_settings SET repository_allowlist='{}' WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    let (qemu, _) = Qemu::start(&app, manager(&fixture)).await?;
    let sandboxes = Sandboxes::with(Arc::new(Live::new(
        app.clone(),
        qemu,
        TIMING,
        BTreeMap::new(),
    )));
    let job = claimed(&app, "963.000001").await?;
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    let outcome = sandboxes
        .start(
            &gate,
            Key::of(&job),
            thread,
            &json!({"repository":"owner/name"}),
        )
        .await;
    assert!(matches!(
        outcome,
        StartOutcome::Refused("select_a_connected_repository_provider")
    ));
    assert!(!policy::opened(&app.db, job.id).await?);
    assert!(empty(&fixture.base.0));
    let audit: (String, String) = sqlx::query_as(
        "SELECT action,sandbox_mode FROM audit_log WHERE run_id=$1 AND operation='Sandbox.Open'",
    )
    .bind(job.id)
    .fetch_one(&app.db)
    .await?;
    assert_eq!(audit, ("access.deny".into(), "repository".into()));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn provisioning_respects_scratch_permissions_and_network_rules(
    db: sqlx::PgPool,
) -> Result<()> {
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let app = enabled(db).await?;
    sqlx::query("UPDATE channel_settings SET network_block_all=true WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    let (qemu, _) = Qemu::start(&app, manager(&fixture)).await?;
    let mut live = Live::new(app.clone(), qemu, TIMING, BTreeMap::new());
    let mut settings = crate::sandbox::readiness::Settings::from_env(|_| None);
    settings.runtime = Some(fixture.base.0.clone());
    live.provisioning = super::super::provision::Host::from_env(&settings, |key| match key {
        "HOOT_SANDBOX_TOOL_SOURCES" => Some("node,bun".into()),
        "HOOT_SANDBOX_TOOLS_START" => Some("node@24".into()),
        _ => None,
    })?;
    let sandboxes = Sandboxes::with(Arc::new(live));
    let job = claimed(&app, "964.000001").await?;
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    let started = sandboxes
        .start(
            &gate,
            Key::of(&job),
            thread,
            &json!({"tools":{"bun":"1.4.4","node":"24"}}),
        )
        .await
        .to_json();
    assert_eq!(
        started["provisioned"]["missing"],
        json!([
            {"tool":"bun","reason":"not_allowlisted"},
            {"tool":"node","reason":"source_refused"}
        ]),
        "{started}"
    );
    assert_eq!(sandboxes.stop(Key::of(&job)).await, StopOutcome::Stopped);
    Ok(())
}
