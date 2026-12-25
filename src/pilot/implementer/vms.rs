//! Background Implementer jobs on real lease-bound VMs: the QEMU supervisor
//! of `sandbox::live` with the fake QEMU of `sandbox::testing`, which serves
//! the real guest daemon, against PostgreSQL.
use super::*;
use crate::sandbox::lease::{Qemu, Timing};
use crate::sandbox::live::{self, Live};
use crate::sandbox::testing::{Fixture, empty, fixture, manager};
use crate::sandbox::tools::{IMPLEMENTER_HOLDS, JobPolicy, Key, StartOutcome, StopOutcome, Thread};
use crate::{Event, queue};

const TIMING: Timing = Timing {
    tick: Duration::from_millis(50),
    lifetime: Duration::from_secs(120),
};

struct Ready {
    p: Pilot,
    fixture: Fixture,
}

/// A pilot with the sandbox on in C1 at revision 1, this host's QEMU
/// supervisor behind the sandbox tools and the Implementer runner on, as
/// `live::install` leaves a ready host. `None` where the kernel cannot run
/// the fake QEMU.
async fn ready(db: PgPool) -> Result<Option<Ready>> {
    let Some(fixture) = fixture("ok") else {
        return Ok(None);
    };
    let p = Pilot::new(db).await?;
    sqlx::query("UPDATE channel_settings SET sandbox=true, sandbox_revision=1 WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    let (qemu, _) = Qemu::start(&p.app, manager(&fixture)).await?;
    let backend = Live::new(
        live::without_sandboxes(&p.app),
        qemu,
        TIMING,
        BTreeMap::new(),
    );
    assert!(p.app.sandboxes.install(Arc::new(backend)));
    p.app.implementer.enable();
    Ok(Some(Ready { p, fixture }))
}

/// The VMs recorded for `run`, oldest first, by state.
async fn vms_of(app: &App, run: uuid::Uuid) -> Result<Vec<(uuid::Uuid, uuid::Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT vm_id, token, state FROM sandbox_vms WHERE run_id=$1 ORDER BY started_at",
    )
    .bind(run)
    .fetch_all(&app.db)
    .await?)
}

async fn vm_states(app: &App, run: uuid::Uuid) -> Result<Vec<String>> {
    Ok(vms_of(app, run)
        .await?
        .into_iter()
        .map(|(_, _, state)| state)
        .collect())
}

async fn token(app: &App, id: uuid::Uuid) -> Option<uuid::Uuid> {
    sqlx::query_scalar("SELECT token FROM implementer_jobs WHERE id=$1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .ok()
        .flatten()
}

/// Wait until `run`'s only VM is running, and return it.
async fn running_vm(app: &App, run: uuid::Uuid) -> uuid::Uuid {
    until("the job's VM", async || {
        vm_states(app, run).await.is_ok_and(|s| s == ["running"])
    })
    .await;
    vms_of(app, run).await.unwrap()[0].0
}

/// Wait until every VM of `run` is proven stopped and the host holds
/// nothing for it.
async fn torn_down(h: &Ready, run: uuid::Uuid) {
    until("the job's VM to be torn down", async || {
        vm_states(&h.p.app, run)
            .await
            .is_ok_and(|s| !s.is_empty() && s.iter().all(|s| s == "stopped"))
    })
    .await;
    until("the host to hold nothing", async || {
        empty(&h.fixture.base.0) && empty(&h.fixture.cgroups.0)
    })
    .await;
}

/// A claimed chat turn of U2 in the job's thread.
async fn chat_turn(app: &App, ts: &str) -> Result<Job> {
    let event = Event {
        team_id: "T1".into(),
        event_id: format!("E{ts}"),
        actor: "U2".into(),
        channel: "C1".into(),
        root: ROOT.into(),
        ts: ts.into(),
        text: "Add these numbers in the sandbox".into(),
        mention: true,
    };
    assert!(queue::admit(app, &event).await?);
    let job = queue::claim(app).await?.expect("a read");
    assert_eq!(job.root, ROOT);
    // No worker renews it here; keep it for the whole test.
    sqlx::query("UPDATE queue_runs SET lease_until=expires_at WHERE id=$1")
        .bind(job.id)
        .execute(&app.db)
        .await?;
    Ok(job)
}

async fn chat_start(app: &App, job: &Job) -> StartOutcome {
    let gate = JobPolicy {
        app,
        job,
        offered: 1,
    };
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    app.sandboxes
        .start(&gate, Key::of(job), thread, &json!({}))
        .await
}

fn spawn_run(app: &App) -> tokio::task::JoinHandle<Result<()>> {
    let app = app.clone();
    tokio::spawn(async move { claim_and_run(&app).await })
}

/// A job runs its command in a VM bound to its own lease, the VM is torn
/// down when it finishes, and its model spend shows in the channel's costs.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_job_runs_commands_in_a_vm_bound_to_its_lease_and_counts_its_spend(
    db: PgPool,
) -> Result<()> {
    let Some(h) = ready(db).await? else {
        return Ok(());
    };
    let app = &h.p.app;
    let turn = tools::host(turn(app, "100.000200", "U2").await?, 1);
    let id = job_id(&start(&turn, "Add two numbers").await);
    h.p.providers.choices.lock().unwrap().extend([
        call(
            "v1",
            run::EXEC,
            json!({"command":"printf 'sum=%s' $((2 + 3)) > sum.txt && cat sum.txt"}),
        ),
        answer("The sum is 5."),
    ]);
    // Hold the final answer, so the VM can be looked at while it runs.
    let gate = hold(&h.p.providers, 1);
    let running = spawn_run(app);
    let vm = running_vm(app, id).await;
    until("the command", async || tool_calls(app, id).await == 1).await;
    let vm_token = vms_of(app, id).await?[0].1;
    assert_eq!(
        Some(vm_token),
        token(app, id).await,
        "bound to the job's lease"
    );
    let row: (String, String, String) =
        sqlx::query_as("SELECT channel, root, mode FROM sandbox_vms WHERE vm_id=$1")
            .bind(vm)
            .fetch_one(&app.db)
            .await?;
    assert_eq!(row, ("C1".into(), ROOT.into(), "scratch".into()));
    assert!(!empty(&h.fixture.base.0), "the guest runs on this host");
    release(&h.p.providers, &gate);
    running.await??;

    assert_eq!(state(app, id).await?, State::Succeeded);
    assert_eq!(vm_states(app, id).await?, ["stopped"]);
    assert!(empty(&h.fixture.base.0));
    assert!(empty(&h.fixture.cgroups.0));
    let posted = results(&h.p.slack);
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].contains("→ exit 0"), "{}", posted[0]);
    assert!(
        posted[0].contains("The workspace was deleted."),
        "{}",
        posted[0]
    );
    // The guest's own output came back through the leased VM.
    let outputs = h.p.providers.prompts.lock().unwrap().clone();
    assert!(
        outputs.iter().any(|r| r.to_string().contains("sum=5")),
        "the command's output reached the model"
    );
    // Both model replies are counted in C1's costs, as a chat turn's are,
    // and in the job's own spend.
    let requests = implementer_requests(&h.p.providers).len() as i64;
    assert_eq!(requests, 2);
    let (counted, micros, unpriced): (i64, i64, i64) = sqlx::query_as(
        "SELECT requests, micros, unpriced FROM channel_costs
         WHERE team_id='T1' AND channel='C1' AND day=(now() AT TIME ZONE 'UTC')::date",
    )
    .fetch_one(&app.db)
    .await?;
    assert_eq!((counted, micros, unpriced), (requests, 1_000 * requests, 0));
    assert_eq!(
        jobs::stored(app, id).await?.unwrap().spend_micros,
        1_000 * requests
    );
    Ok(())
}

/// Stop in the middle of a command cancels it and tears the VM down.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn stop_mid_command_tears_down_the_jobs_vm(db: PgPool) -> Result<()> {
    let Some(h) = ready(db).await? else {
        return Ok(());
    };
    let app = &h.p.app;
    let turn = tools::host(turn(app, "100.000210", "U2").await?, 1);
    let id = job_id(&start(&turn, "Run something long").await);
    h.p.providers.choices.lock().unwrap().extend([
        call(
            "s1",
            run::EXEC,
            json!({"command":"sleep 25", "timeout": 60}),
        ),
        answer("never reached"),
    ]);
    let started = std::time::Instant::now();
    let running = spawn_run(app);
    running_vm(app, id).await;
    until("the command", async || tool_calls(app, id).await == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stopped = turn.call(tools::STOP, json!({})).await;
    assert_eq!(stopped["status"], "stopped", "{stopped}");
    running.await??;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(state(app, id).await?, State::Stopped);
    torn_down(&h, id).await;
    assert_eq!(implementer_requests(&h.p.providers).len(), 1);
    assert!(results(&h.p.slack).is_empty());
    Ok(())
}

/// A job past its deadline loses its VM and expires.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_deadline_tears_down_the_jobs_vm(db: PgPool) -> Result<()> {
    let Some(h) = ready(db).await? else {
        return Ok(());
    };
    let app = &h.p.app;
    let turn = tools::host(turn(app, "100.000220", "U2").await?, 1);
    let id = job_id(&start(&turn, "Run something long").await);
    sqlx::query("UPDATE implementer_jobs SET deadline=now() + interval '3 seconds' WHERE id=$1")
        .bind(id)
        .execute(&app.db)
        .await?;
    h.p.providers.choices.lock().unwrap().extend([
        call(
            "d1",
            run::EXEC,
            json!({"command":"sleep 25", "timeout": 60}),
        ),
        answer("never reached"),
    ]);
    let started = std::time::Instant::now();
    let running = spawn_run(app);
    running_vm(app, id).await;
    running.await??;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(state(app, id).await?, State::Expired);
    torn_down(&h, id).await;
    Ok(())
}

/// Turning the sandbox off stops the job's VM before the job ends, and its
/// result is withheld.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn turning_the_sandbox_off_tears_down_the_jobs_vm(db: PgPool) -> Result<()> {
    let Some(h) = ready(db).await? else {
        return Ok(());
    };
    let app = &h.p.app;
    let turn = tools::host(turn(app, "100.000230", "U2").await?, 1);
    let id = job_id(&start(&turn, "Run something long").await);
    h.p.providers.choices.lock().unwrap().extend([
        call(
            "o1",
            run::EXEC,
            json!({"command":"sleep 25", "timeout": 60}),
        ),
        answer("Stopped early."),
    ]);
    let running = spawn_run(app);
    running_vm(app, id).await;
    until("the command", async || tool_calls(app, id).await == 1).await;
    sqlx::query("UPDATE channel_settings SET sandbox=false, sandbox_revision=2 WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    // The VM's own watchdog stops it, while the job still holds its lease.
    torn_down(&h, id).await;
    running.await??;
    assert!(results(&h.p.slack).is_empty(), "the result is withheld");
    let denied: Vec<String> = sqlx::query_scalar(
        "SELECT reason FROM audit_log WHERE run_id=$1 AND operation='Sandbox.Deliver'
           AND action='access.deny'",
    )
    .bind(id)
    .fetch_all(&app.db)
    .await?;
    assert_eq!(denied, ["sandbox_off"]);
    Ok(())
}

/// A job whose lease is lost loses its VM within a few checks, long before
/// its worker's next renewal; reconciling it leaves nothing behind.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_lost_lease_tears_down_the_vm_and_the_reconciled_job_keeps_none(
    db: PgPool,
) -> Result<()> {
    let Some(h) = ready(db).await? else {
        return Ok(());
    };
    let app = &h.p.app;
    let turn = tools::host(turn(app, "100.000240", "U2").await?, 1);
    let id = job_id(&start(&turn, "Run something long").await);
    h.p.providers.choices.lock().unwrap().extend([
        call(
            "l1",
            run::EXEC,
            json!({"command":"sleep 25", "timeout": 60}),
        ),
        answer("never reached"),
    ]);
    let running = spawn_run(app);
    running_vm(app, id).await;
    until("the command", async || tool_calls(app, id).await == 1).await;
    // As if this worker stalled past its lease.
    sqlx::query("UPDATE implementer_jobs SET lease_until=now() - interval '1 second' WHERE id=$1")
        .bind(id)
        .execute(&app.db)
        .await?;
    let lost = std::time::Instant::now();
    until("the VM to stop", async || {
        vm_states(app, id).await.is_ok_and(|s| s == ["stopped"])
    })
    .await;
    // The worker renews every 10 seconds; the VM's own check came first.
    assert!(lost.elapsed() < Duration::from_secs(5));
    // Another process reconciles the job; the worker then gives up.
    let reconciled = jobs::reconcile(app).await?;
    assert_eq!(reconciled.interrupted, 1);
    running.await??;
    assert_eq!(state(app, id).await?, State::Interrupted);
    torn_down(&h, id).await;
    assert!(results(&h.p.slack).is_empty());
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox_vms WHERE state<>'stopped'")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(held, 0);
    Ok(())
}

/// One sandbox writer per thread: a chat turn cannot start a sandbox while
/// the thread's job holds its VM, and a job waits for a chat turn's VM, while
/// its status and Stop keep working.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_thread_has_one_vm_whether_a_job_or_a_chat_turn_holds_it(db: PgPool) -> Result<()> {
    let Some(h) = ready(db).await? else {
        return Ok(());
    };
    let app = &h.p.app;

    // A job holds the thread's VM: a chat turn's start is refused.
    let first = tools::host(turn(app, "100.000250", "U2").await?, 1);
    let id = job_id(&start(&first, "Hold the sandbox").await);
    h.p.providers.choices.lock().unwrap().extend([
        call("h1", run::EXEC, json!({"command":"echo held"})),
        answer("Done holding."),
    ]);
    let gate = hold(&h.p.providers, 1);
    let running = spawn_run(app);
    running_vm(app, id).await;
    let chat = chat_turn(app, "100.000251").await?;
    match chat_start(app, &chat).await {
        StartOutcome::Refused(reason) => assert_eq!(reason, IMPLEMENTER_HOLDS),
        other => panic!("started: {}", other.to_json()),
    }
    assert!(vms_of(app, chat.id).await?.is_empty(), "nothing booted");
    let refusal = StartOutcome::Refused(IMPLEMENTER_HOLDS).to_json();
    assert!(
        refusal["hint"]
            .as_str()
            .unwrap()
            .contains("one sandbox at a time")
    );
    // The job's controls still work while it holds the VM.
    let status = first.call(tools::STATUS, json!({})).await;
    assert_eq!(status["job"]["state"], "working", "{status}");
    release(&h.p.providers, &gate);
    running.await??;
    assert_eq!(state(app, id).await?, State::Succeeded);
    torn_down(&h, id).await;
    // Once the job's VM is gone, the same chat turn may start one.
    let chat_open = match chat_start(app, &chat).await {
        StartOutcome::Started { open, .. } => open,
        other => panic!("not started: {}", other.to_json()),
    };
    drop(chat_open);
    assert_eq!(vm_states(app, chat.id).await?, ["running"]);

    // A chat turn holds the thread's VM: a new job waits, and can be stopped
    // while it waits.
    let second = tools::host(turn(app, "100.000252", "U2").await?, 1);
    let waiting = job_id(&start(&second, "Wait for the sandbox").await);
    let running = spawn_run(app);
    until("the job to wait", async || {
        jobs::stored(app, waiting)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| s.note == "Waiting for this thread's sandbox")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(vms_of(app, waiting).await?.is_empty());
    let status = second.call(tools::STATUS, json!({})).await;
    assert_eq!(status["job"]["state"], "working", "{status}");
    let stopped = second.call(tools::STOP, json!({})).await;
    assert_eq!(stopped["status"], "stopped", "{stopped}");
    running.await??;
    assert_eq!(state(app, waiting).await?, State::Stopped);
    assert!(vms_of(app, waiting).await?.is_empty());
    assert_eq!(implementer_requests(&h.p.providers).len(), 2);

    // Another job waits until the chat turn stops its VM, then runs.
    let third = tools::host(turn(app, "100.000253", "U2").await?, 1);
    let after = job_id(&start(&third, "Run after the chat turn").await);
    h.p.providers.choices.lock().unwrap().extend([
        call("a1", run::EXEC, json!({"command":"echo after"})),
        answer("Ran after the chat turn."),
    ]);
    let running = spawn_run(app);
    until("the job to wait", async || {
        jobs::stored(app, after)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| s.note == "Waiting for this thread's sandbox")
    })
    .await;
    // Steering is accepted while it waits.
    let steered = third
        .call(tools::STEER, json!({"direction":"Print after."}))
        .await;
    assert_eq!(steered["status"], "queued", "{steered}");
    assert!(vms_of(app, after).await?.is_empty());
    assert_eq!(
        app.sandboxes.stop(Key::of(&chat)).await,
        StopOutcome::Stopped
    );
    running.await??;
    assert_eq!(state(app, after).await?, State::Succeeded);
    assert_eq!(vm_states(app, after).await?, ["stopped"]);
    let posted = results(&h.p.slack);
    assert!(
        posted.last().unwrap().contains("echo after → exit 0"),
        "{posted:?}"
    );
    // The direction reached the model before its first turn.
    let requests = implementer_requests(&h.p.providers);
    assert!(requests[2].to_string().contains("Print after."));
    assert!(empty(&h.fixture.base.0));
    Ok(())
}

/// A job that waits for a chat turn's VM past its deadline expires without
/// ever booting one.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_job_waiting_for_the_thread_expires_at_its_deadline(db: PgPool) -> Result<()> {
    let Some(h) = ready(db).await? else {
        return Ok(());
    };
    let app = &h.p.app;
    let chat = chat_turn(app, "100.000260").await?;
    assert!(matches!(
        chat_start(app, &chat).await,
        StartOutcome::Started { .. }
    ));
    let turn = tools::host(turn(app, "100.000261", "U2").await?, 1);
    let id = job_id(&start(&turn, "Wait").await);
    sqlx::query("UPDATE implementer_jobs SET deadline=now() + interval '2 seconds' WHERE id=$1")
        .bind(id)
        .execute(&app.db)
        .await?;
    claim_and_run(app).await?;
    assert_eq!(state(app, id).await?, State::Expired);
    assert!(vms_of(app, id).await?.is_empty());
    assert!(implementer_requests(&h.p.providers).is_empty());
    app.sandboxes.finish(chat.id).await;
    Ok(())
}

/// The runner turns on only with this host's VM supervisor, where the chat
/// sandbox tools turn on. A host that is not ready runs neither and claims
/// no job.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_runner_turns_on_only_on_a_ready_host(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    sqlx::query("UPDATE channel_settings SET sandbox=true, sandbox_revision=1 WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    // Not ready: `lease::prepare` found no usable host.
    assert!(p.app.sandbox.is_none());
    assert!(!live::install(&p.app).await);
    assert!(!p.app.sandboxes.available());
    assert!(!p.app.implementer.enabled());
    let chat = turn(&p.app, "100.000270", "U2").await?;
    assert_eq!(tools::offered_for_test(&p.app, &chat.1, true).await, None);
    // A job queued anyway is never claimed here.
    let queued = job_id(&start(&tools::host(chat, 1), "Never runs here").await);
    let (drain, rx) = tokio::sync::watch::channel(());
    let serving = tokio::spawn(run::serve(p.app.clone(), rx));
    tokio::time::sleep(Duration::from_millis(500)).await;
    p.app.implementer.wake();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(state(&p.app, queued).await?, State::Queued);
    drop(drain);
    serving.await?;

    // Ready: the supervisor backs the tools, and the runner turns on with it.
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let (qemu, _) = Qemu::start(&p.app, manager(&fixture)).await?;
    p.app.sandbox = Some(qemu);
    assert!(live::install(&p.app).await);
    assert!(p.app.sandboxes.available());
    assert!(p.app.implementer.enabled());
    let chat = turn(&p.app, "100.000271", "U2").await?;
    assert_eq!(
        tools::offered_for_test(&p.app, &chat.1, true).await,
        Some(1)
    );
    // Installing again changes nothing.
    assert!(!live::install(&p.app).await);
    Ok(())
}
