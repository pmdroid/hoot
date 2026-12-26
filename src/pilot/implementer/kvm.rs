//! The background Implementer's qualification run: one scenario through the
//! real chat turn, admission, runner, lease-bound VM, Slack controls and
//! delivery, with a scripted model and synthetic Slack.
//!
//! A requester starts a job from a chat turn and gets a progress message with
//! a Stop button. The runner claims it and boots its VM; the model writes a
//! tiny Python module and its test, the test fails, a direction arrives
//! mid-run and is applied once before the next model turn, the model fixes
//! the code and the identical command passes. The job's summary is posted
//! once with the commands' real exit statuses. A second job in another
//! thread starts `sleep 600`; the requester presses Stop mid-command, the
//! command is cancelled, the VM is torn down and nothing is posted. At the
//! end no runtime directory, cgroup or unstopped VM row is left, and a report
//! line gives the timings.
//!
//! It runs two ways, chosen only by the environment, like
//! `sandbox::qualify`:
//!
//! - **In the PostgreSQL suite** (`make test-db`), against the fake QEMU of
//!   `sandbox::testing`, which serves the real guest daemon on this host. The
//!   fix is a `sed` command there, because the fake has no guest image with
//!   the edit helper.
//! - **On a KVM host**, with `HOOT_SANDBOX_QUALIFY=1` and the same
//!   `HOOT_SANDBOX_*` variables as Hoot, against the real guest image, real
//!   KVM and the delegated cgroups. The fix is a `sandbox_edit` there.
//!   `make test-implementer-kvm` runs it. See docs/sandbox.md, "Background
//!   Implementer".
use super::*;
use crate::sandbox::lease::{Qemu, Timing};
use crate::sandbox::live::{self, Live};
use crate::sandbox::manager::Manager;
use crate::sandbox::{qualify, readiness, testing};
use std::time::Instant;

/// The second job's thread.
const OTHER: &str = "200.000700";

/// Writes the module with its bug and its test.
const FILES: &str = "cat > revenue.py <<'EOF'\ndef revenue(units, price):\n    return units + price\nEOF\n\
cat > test_revenue.py <<'EOF'\nimport unittest\nfrom revenue import revenue\n\n\
class Revenue(unittest.TestCase):\n    def test_multiplies(self):\n        \
self.assertEqual(revenue(3, 2.5), 7.5)\n\nunittest.main()\nEOF";

/// The same command before and after the fix. `-B`: an edit within the same
/// second and size would otherwise run stale bytecode.
const TEST: &str = "python3 -B test_revenue.py";

const DIRECTION: &str = "KVM-DIRECTION: fix revenue.py and leave the test as it is.";

struct Bench {
    p: Pilot,
    manager: Arc<Manager>,
    kvm: bool,
    /// The fake QEMU's directories, kept alive for the test.
    _fixture: Option<testing::Fixture>,
}

/// A pilot with the sandbox on in C1 at revision 1 and this host's QEMU
/// supervisor behind the sandbox tools, as `live::install` leaves a ready
/// host. The runner is on but not yet serving. `None` where the kernel
/// cannot run the fake QEMU.
async fn bench(db: PgPool) -> Result<Option<Bench>> {
    let kvm = qualify::on_kvm();
    let (manager, fixture, runtimes, timing) = if kvm {
        let settings = readiness::Settings::from_env(|name| std::env::var_os(name));
        let manager = tokio::task::spawn_blocking(qualify::kvm_manager).await?;
        (
            manager,
            None,
            readiness::runtimes(&settings),
            Timing::default(),
        )
    } else {
        let Some(fixture) = testing::fixture("ok") else {
            return Ok(None);
        };
        let timing = Timing {
            tick: Duration::from_millis(50),
            lifetime: Duration::from_secs(120),
        };
        (
            testing::manager(&fixture),
            Some(fixture),
            BTreeMap::new(),
            timing,
        )
    };
    let p = Pilot::new(db).await?;
    sqlx::query("UPDATE channel_settings SET sandbox=true, sandbox_revision=1 WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    let (qemu, _) = Qemu::start(&p.app, manager.clone()).await?;
    let backend = Live::new(live::without_sandboxes(&p.app), qemu, timing, runtimes);
    assert!(p.app.sandboxes.install(Arc::new(backend)));
    p.app.implementer.enable();
    Ok(Some(Bench {
        p,
        manager,
        kvm,
        _fixture: fixture,
    }))
}

/// Poll `check` every 10 ms for at most `limit`, and return when it held.
async fn within(what: &str, limit: Duration, mut check: impl AsyncFnMut() -> bool) -> Instant {
    let begun = Instant::now();
    loop {
        if check().await {
            return Instant::now();
        }
        assert!(begun.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn vm_states(app: &App, run: uuid::Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM sandbox_vms WHERE run_id=$1 ORDER BY started_at")
        .bind(run)
        .fetch_all(&app.db)
        .await
        .unwrap_or_default()
}

/// What this host still holds for any guest: runtime directories and cgroups.
async fn held(manager: &Arc<Manager>) -> Vec<String> {
    let manager = manager.clone();
    tokio::task::spawn_blocking(move || manager.held())
        .await
        .unwrap()
        .unwrap()
}

/// The VM rows of the thread `root` that are not proven stopped.
async fn unstopped(app: &App, root: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM sandbox_vms WHERE root=$1 AND state<>'stopped'")
        .bind(root)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The result posts in the thread `root`.
fn results_in(slack: &FakeSlack, root: &str) -> Vec<String> {
    let in_root: Vec<bool> = slack
        .plan_posts
        .lock()
        .unwrap()
        .iter()
        .filter(|body| body["metadata"]["event_type"] == "hoot_implementer_result")
        .map(|body| body["thread_ts"] == root)
        .collect();
    results(slack)
        .into_iter()
        .zip(in_root)
        .filter_map(|(text, here)| here.then_some(text))
        .collect()
}

fn arrivals(providers: &FakeProviders) -> Vec<Instant> {
    providers.arrived_at.lock().unwrap().clone()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn implementer_runs_steers_and_stops_in_a_guest(db: PgPool) -> Result<()> {
    let Some(b) = bench(db).await? else {
        return Ok(());
    };
    let (p, app) = (&b.p, &b.p.app);
    let boot_limit = Duration::from_secs(90);

    // 1. A requester starts a job from a chat turn: it is queued, the turn
    // acknowledges it and a progress message with Stop is posted.
    p.providers.choices.lock().unwrap().extend([
        call(
            "c1",
            tools::START,
            json!({"task":"Fix revenue() in revenue.py so its unit test passes."}),
        ),
        answer("Started a background job; it will post here."),
    ]);
    p.ask(1, "U2", "Please fix the revenue test in the background")
        .await?;
    assert!(
        p.slack.sent.lock().unwrap()[0]
            .3
            .contains("Started a background job")
    );
    let first: uuid::Uuid = sqlx::query_scalar("SELECT id FROM implementer_jobs WHERE root=$1")
        .bind(ROOT)
        .fetch_one(&app.db)
        .await?;
    assert_eq!(state(app, first).await?, State::Queued);
    let progress = p
        .slack
        .plan_posts
        .lock()
        .unwrap()
        .iter()
        .find(|b| b.to_string().contains(controls::STOP_ACTION))
        .cloned()
        .expect("a progress message with Stop");
    assert_eq!(progress["thread_ts"], ROOT);
    assert_eq!(
        progress["blocks"][1]["elements"][0]["value"],
        first.to_string()
    );
    assert!(vm_states(app, first).await.is_empty(), "nothing booted yet");

    // 2. The runner claims it and boots its VM. The model writes the code
    // and its test, runs the test, which fails, fixes the code and runs the
    // identical command again, which passes.
    let fix = if b.kvm {
        call(
            "r3",
            run::EDIT,
            json!({"changes":[{"op":"update","path":"revenue.py",
                "hunks":[{"old":"units + price","new":"units * price"}]}]}),
        )
    } else {
        call(
            "r3",
            run::EXEC,
            json!({"command":"sed -i 's/units + price/units * price/' revenue.py"}),
        )
    };
    p.providers.choices.lock().unwrap().extend([
        call("r1", run::EXEC, json!({"command": FILES, "timeout": 60})),
        call("r2", run::EXEC, json!({"command": TEST, "timeout": 60})),
        fix,
        call("r4", run::EXEC, json!({"command": TEST, "timeout": 60})),
        answer("revenue() now multiplies units by price; the test passes."),
    ]);
    // The first model turn goes through; the second waits at the gate.
    let base = arrivals(&p.providers).len();
    let gate = hold(&p.providers, 1);
    let (drain, rx) = tokio::sync::watch::channel(());
    let claimed = Instant::now();
    let serving = tokio::spawn(run::serve(app.clone(), rx));
    let ready = within("the first job's VM", boot_limit, async || {
        vm_states(app, first).await == ["running"]
    })
    .await;
    let boot_first = ready - claimed;
    assert!(!held(&b.manager).await.is_empty(), "the guest runs here");

    // 3. A direction sent while the model works on its second turn is applied
    // once, before the turn after it.
    within(
        "the second model turn",
        Duration::from_secs(60),
        async || arrivals(&p.providers).len() == base + 2,
    )
    .await;
    let steer = tools::host(turn(app, "100.000020", "U2").await?, 1);
    let steered = steer
        .call(tools::STEER, json!({"direction": DIRECTION}))
        .await;
    assert_eq!(steered["status"], "queued", "{steered}");
    release(&p.providers, &gate);
    let gone = within(
        "the first job's VM to stop",
        Duration::from_secs(120),
        async || vm_states(app, first).await == ["stopped"],
    )
    .await;
    within(
        "the first job to end",
        Duration::from_secs(30),
        async || state(app, first).await.is_ok_and(|s| s == State::Succeeded),
    )
    .await;
    let times = arrivals(&p.providers);
    assert_eq!(times.len(), base + 5, "five model turns");
    let first_command = times[base + 1] - times[base];
    let teardown = gone - times[base + 4];

    let requests = implementer_requests(&p.providers);
    assert_eq!(requests.len(), 5);
    let systems: Vec<String> = requests
        .iter()
        .map(|r| r["messages"][0]["content"].to_string())
        .collect();
    for (n, system) in systems.iter().enumerate() {
        let expected = usize::from(n >= 2);
        assert_eq!(
            system.matches("KVM-DIRECTION").count(),
            expected,
            "turn {n}: {system}"
        );
    }
    let directions: Vec<String> =
        sqlx::query_scalar("SELECT state FROM implementer_directions WHERE job_id=$1")
            .bind(first)
            .fetch_all(&app.db)
            .await?;
    assert_eq!(directions, ["applied"]);
    // The guest's own output reached the model.
    assert!(
        requests[2].to_string().contains("FAILED (failures=1)"),
        "the failing test's output reached the model"
    );

    // The summary was posted once, with the outcomes the guest reported.
    within(
        "the first job's summary",
        Duration::from_secs(30),
        async || !results_in(&p.slack, ROOT).is_empty(),
    )
    .await;
    let posted = results_in(&p.slack, ROOT);
    assert_eq!(posted.len(), 1, "{posted:?}");
    let summary = &posted[0];
    let last_command = if b.kvm { 3 } else { 4 };
    assert!(!summary.contains(TEST));
    let mut parts = vec![
        "Background Implementer finished.".to_owned(),
        "Command 2 → exit 1".to_owned(),
        format!("Command {last_command} → exit 0"),
        "Applied 1 direction from the requester.".into(),
        "Used 4 of 200 tool calls.".into(),
        "The workspace was deleted.".into(),
    ];
    if b.kvm {
        parts.push("changed revenue.py".into());
    } else {
        parts.push("Command 3 → exit 0".into());
    }
    for part in &parts {
        assert!(summary.contains(part.as_str()), "{part}: {summary}");
    }
    assert!(
        summary.find("Command 2 → exit 1")
            < summary.find(&format!("Command {last_command} → exit 0")),
        "{summary}"
    );

    // 4. A second job in another thread starts a long command, and its
    // requester presses Stop in the middle of it.
    p.providers.choices.lock().unwrap().extend([
        call(
            "s1",
            run::EXEC,
            json!({"command":"sleep 600", "timeout": 120}),
        ),
        answer("never reached"),
    ]);
    let mut scope = turn(app, "100.000030", "U2").await?;
    Arc::get_mut(&mut scope).unwrap().1.root = OTHER.into();
    let other = tools::host(scope, 1);
    let queued = Instant::now();
    let second = job_id(&start(&other, "Run the long check").await);
    let ready = within("the second job's VM", boot_limit, async || {
        vm_states(app, second).await == ["running"]
    })
    .await;
    let boot_second = ready - queued;
    within("the long command", Duration::from_secs(60), async || {
        tool_calls(app, second).await == 1
    })
    .await;
    // Let `sleep` start in the guest.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(state(app, second).await?, State::Working);
    let progress = jobs::stored(app, second)
        .await?
        .unwrap()
        .progress_ts
        .unwrap();
    let pressed = Instant::now();
    crate::slack::commit(
        app,
        &json!({"type":"interactive","envelope_id":"implementer-kvm-stop",
            "payload": stop_click_in(second, "U2", &progress, OTHER)}),
    )
    .await?;
    let manager = &b.manager;
    let gone = within(
        "the second job's VM to be gone",
        Duration::from_secs(60),
        async || vm_states(app, second).await == ["stopped"] && held(manager).await.is_empty(),
    )
    .await;
    let stop = gone - pressed;
    within(
        "the second job to stop",
        Duration::from_secs(30),
        async || state(app, second).await.is_ok_and(|s| s == State::Stopped),
    )
    .await;
    // Well before `sleep 600` or its 120-second timeout could end it.
    assert!(stop < Duration::from_secs(20), "stop took {stop:?}");
    drop(drain);
    serving.await?;

    // 5. Both VMs are gone and both threads are free. The stopped job posted
    // nothing and made only its first model turn.
    let orphans = held(&b.manager).await;
    let rows = unstopped(app, ROOT).await + unstopped(app, OTHER).await;
    assert!(orphans.is_empty(), "left behind: {orphans:?}");
    assert_eq!(rows, 0, "a thread is still held");
    assert_eq!(vm_states(app, first).await, ["stopped"]);
    assert_eq!(vm_states(app, second).await, ["stopped"]);
    assert_eq!(implementer_requests(&p.providers).len(), 6);
    assert!(results_in(&p.slack, OTHER).is_empty());
    assert_eq!(results(&p.slack).len(), 1);
    let last = p.slack.updates.lock().unwrap().last().cloned().unwrap();
    assert!(last["text"].as_str().unwrap().contains("stopped"), "{last}");

    // 6. The report.
    eprintln!(
        "\nimplementer qualification ({}): boot {boot_first:?} (runner start to VM ready) \
         and {boot_second:?} (queued to VM ready), first command {first_command:?}, \
         stop press to VM gone {stop:?}, teardown {teardown:?} (last model turn to VM \
         stopped), orphans: runtime directories and cgroups {}, unstopped VM rows {rows}",
        if b.kvm { "KVM" } else { "fake QEMU" },
        orphans.len(),
    );
    Ok(())
}
