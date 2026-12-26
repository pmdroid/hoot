//! `sandbox_start` and `sandbox_stop` against a stand-in supervisor that
//! serves the real guest daemon in process, one daemon and one empty
//! directory per VM.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hoot_guestd::{Daemon, DaemonConfig};
use hoot_sandbox_protocol::JobId;
use hoot_sandbox_protocol::client::{ClientConfig, GuestClient};

use super::super::ops::{ExecArgs, ExecState};
use super::*;

fn dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hoot-sandbox-tools-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Boots a real daemon for each start and records what it was asked.
#[derive(Default)]
pub(super) struct Supervisor {
    starts: Mutex<Vec<Start>>,
    stops: Mutex<Vec<String>>,
    running: Mutex<HashMap<String, PathBuf>>,
    fail_start: std::sync::atomic::AtomicBool,
    /// Stops that fail before one succeeds.
    fail_stops: Mutex<usize>,
}

#[async_trait]
impl Lifecycle for Supervisor {
    async fn start(&self, start: &Start, _: Option<Owner<'_>>) -> anyhow::Result<Started> {
        // Long enough for concurrent starts to overlap.
        tokio::time::sleep(Duration::from_millis(30)).await;
        self.starts.lock().unwrap().push(start.clone());
        if self.fail_start.load(Ordering::SeqCst) {
            anyhow::bail!("no capacity at /var/lib/hoot/secret");
        }
        let workspace = dir();
        let daemon = Daemon::new(DaemonConfig {
            workspace: workspace.clone(),
            home: None,
            run_as: None,
            limits: GuestLimits {
                max_output_limit: 1 << 20,
                max_timeout_ms: 30_000,
                max_concurrent: 4,
            },
            max_retained_ops: 32,
            max_remembered_ops: 64,
            kill_grace: Duration::from_millis(300),
        });
        let (host, end) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move { daemon.serve(end).await });
        let client =
            GuestClient::connect(host, JobId::new("job-1")?, ClientConfig::default()).await?;
        let vm = format!("vm-{}", start.disk);
        self.running.lock().unwrap().insert(vm.clone(), workspace);
        Ok(Started {
            repository: None,
            vm,
            guest: Arc::new(client),
            provisioned: Default::default(),
            outbound: false,
            downloads: std::sync::Arc::new(1.into()),
            runtimes: BTreeMap::from([
                ("python".to_owned(), "3.13.5-1".to_owned()),
                ("node".to_owned(), "20.19.2+dfsg-1".to_owned()),
            ]),
        })
    }

    async fn stop(&self, vm: &str) -> anyhow::Result<()> {
        self.stops.lock().unwrap().push(vm.to_owned());
        {
            let mut fail = self.fail_stops.lock().unwrap();
            if *fail > 0 {
                *fail -= 1;
                anyhow::bail!("stop timed out");
            }
        }
        if let Some(dir) = self.running.lock().unwrap().remove(vm) {
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok(())
    }
}

impl Supervisor {
    pub(super) fn starts(&self) -> usize {
        self.starts.lock().unwrap().len()
    }
    pub(super) fn stops(&self) -> usize {
        self.stops.lock().unwrap().len()
    }
}

fn decision(allowed: bool, reason: &'static str) -> Decision {
    Decision { allowed, reason }
}

/// Answers like the real policy and records what it was asked.
struct Rules {
    open: Mutex<Decision>,
    allow: Mutex<Decision>,
    opened: Mutex<Vec<Mode>>,
    checked: AtomicUsize,
}

fn rules() -> Rules {
    Rules {
        open: Mutex::new(decision(true, "scratch")),
        allow: Mutex::new(decision(true, "scratch")),
        opened: Mutex::default(),
        checked: AtomicUsize::new(0),
    }
}

#[async_trait]
impl Gate for Rules {
    async fn allow(&self, _action: Action) -> Decision {
        self.checked.fetch_add(1, Ordering::SeqCst);
        *self.allow.lock().unwrap()
    }
}

#[async_trait]
impl Policy for Rules {
    async fn open(&self, mode: Mode) -> Decision {
        self.opened.lock().unwrap().push(mode);
        if mode == Mode::Repository {
            // The real policy denies every repository today.
            let open = *self.open.lock().unwrap();
            return if open.allowed {
                decision(false, "repository_unavailable")
            } else {
                open
            };
        }
        *self.open.lock().unwrap()
    }
}

fn key() -> Key {
    Key {
        run: Uuid::new_v4(),
        token: Uuid::new_v4(),
    }
}

const THREAD: Thread<'static> = Thread {
    channel: "C1",
    root: "1700000000.000100",
};

fn table() -> (Arc<Supervisor>, Sandboxes) {
    let supervisor = Arc::new(Supervisor::default());
    let sandboxes = Sandboxes::with(supervisor.clone());
    (supervisor, sandboxes)
}

fn opened(outcome: StartOutcome) -> (Arc<Open>, bool) {
    match outcome {
        StartOutcome::Started { open, already } => (open, already),
        other => panic!("not started: {}", other.to_json()),
    }
}

fn refused(outcome: StartOutcome) -> &'static str {
    match outcome {
        StartOutcome::Refused(reason) => reason,
        other => panic!("not refused: {}", other.to_json()),
    }
}

async fn run(
    open: &Open,
    gate: &dyn Gate,
    op: &str,
    command: &str,
) -> super::super::ops::ExecReport {
    open.session
        .exec(
            gate,
            OperationId::new(op).unwrap(),
            &ExecArgs {
                command: command.into(),
                cwd: None,
                timeout_secs: None,
            },
            Duration::from_secs(60),
            std::future::pending(),
        )
        .await
}

#[tokio::test]
async fn a_start_with_no_arguments_opens_an_empty_offline_scratch_workspace() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let outcome = sandboxes.start(&policy, key, THREAD, &json!({})).await;
    let json = outcome.to_json();
    assert_eq!(json["status"], "started");
    assert_eq!(json["already_started"], false);
    assert_eq!(json["workspace"]["mode"], "scratch");
    assert_eq!(json["cwd"], "/workspace");
    assert_eq!(json["shell"], "/bin/sh");
    assert_eq!(json["offline"], true);
    assert_eq!(json["utilities"]["python"], "3.13.5-1");
    // No VM ID, disk or host path reaches the model.
    let text = json.to_string();
    assert!(!text.contains("vm-") && !text.contains("/tmp"), "{text}");

    let starts = supervisor.starts.lock().unwrap().clone();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].run, key.run);
    assert_eq!(starts[0].token, key.token);
    assert_eq!(starts[0].target, Target::Scratch);
    assert_eq!(starts[0].channel, "C1");
    assert_eq!(*policy.opened.lock().unwrap(), vec![Mode::Scratch]);

    // The workspace is empty and commands run in the guest.
    let (open, _) = opened(outcome);
    let report = run(&open, &policy, "op-1", "ls -A | wc -l").await;
    assert_eq!(report.state, ExecState::Exited { code: 0 });
    assert_eq!(report.stdout.text.trim(), "0");
}

#[tokio::test]
async fn a_null_argument_is_scratch_too() {
    assert_eq!(parse(&Value::Null), Ok(Target::Scratch));
    assert_eq!(parse(&json!({})), Ok(Target::Scratch));
}

#[tokio::test]
async fn a_repeated_start_returns_the_same_workspace() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (first, already) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    assert!(!already);
    let wrote = run(&first, &policy, "op-1", "echo kept > note.txt").await;
    assert_eq!(wrote.state, ExecState::Exited { code: 0 });

    let (second, already) = opened(sandboxes.start(&policy, key, THREAD, &Value::Null).await);
    assert!(already);
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(second.disk(), first.disk());
    let read = run(&second, &policy, "op-2", "cat note.txt").await;
    assert_eq!(read.stdout.text, "kept\n");
    assert_eq!(supervisor.starts(), 1);
    // Each start is still authorized.
    assert_eq!(policy.opened.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_start_for_another_target_is_refused() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    let outcome = sandboxes
        .start(&policy, key, THREAD, &json!({"repository": "acme/api"}))
        .await;
    assert_eq!(refused(outcome), "target_change");
    assert_eq!(supervisor.starts(), 1);
    // The open workspace is untouched.
    assert!(sandboxes.sandbox(key).await.is_ok());
}

#[tokio::test]
async fn a_repository_is_refused_and_audited_as_a_repository_request() {
    let (supervisor, sandboxes) = table();
    for (args, reason) in [
        (json!({"repository": "acme/api"}), "repository_unavailable"),
        (
            json!({"repository": "acme/api", "revision": "4f2a9c1"}),
            "invalid_revision",
        ),
        (json!({"repository": "../../etc"}), "malformed_repository"),
        (json!({"repository": 7}), "malformed_repository"),
        (json!({"ref": "main"}), "repository_metadata"),
        (
            json!({"commit": "4f2a9c1", "path": "src"}),
            "repository_metadata",
        ),
    ] {
        let policy = rules();
        let outcome = sandboxes.start(&policy, key(), THREAD, &args).await;
        assert_eq!(refused(outcome), reason, "{args}");
        assert_eq!(
            *policy.opened.lock().unwrap(),
            vec![Mode::Repository],
            "{args}"
        );
    }
    assert_eq!(supervisor.starts(), 0);
}

#[tokio::test]
async fn a_repository_refusal_reports_a_lost_lease_first() {
    let (_, sandboxes) = table();
    let policy = rules();
    *policy.open.lock().unwrap() = decision(false, "lease");
    let outcome = sandboxes
        .start(&policy, key(), THREAD, &json!({"ref": "main"}))
        .await;
    assert_eq!(refused(outcome), "lease");
}

#[tokio::test]
async fn the_caller_cannot_pick_a_vm_disk_or_host() {
    let (supervisor, sandboxes) = table();
    for args in [
        json!({"vm": "vm-1"}),
        json!({"vm_id": "1"}),
        json!({"disk": "d"}),
        json!({"host": "worker-2"}),
        json!({"sandbox_id": "s"}),
        json!({"workspace": "/workspace"}),
        json!({"vm": "vm-1", "repository": "acme/api"}),
    ] {
        let policy = rules();
        let outcome = sandboxes.start(&policy, key(), THREAD, &args).await;
        assert_eq!(refused(outcome), "vm_selection", "{args}");
        assert!(policy.opened.lock().unwrap().is_empty());
    }
    assert_eq!(supervisor.starts(), 0);
}

#[tokio::test]
async fn unknown_and_malformed_arguments_are_refused() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    for (args, reason) in [
        (json!({"network": true}), "unknown_argument"),
        (json!({"mode": "scratch"}), "unknown_argument"),
        (json!([]), "invalid_arguments"),
        (json!("scratch"), "invalid_arguments"),
    ] {
        let outcome = sandboxes.start(&policy, key(), THREAD, &args).await;
        assert_eq!(refused(outcome), reason, "{args}");
    }
    assert_eq!(supervisor.starts(), 0);
}

#[tokio::test]
async fn a_denied_policy_starts_nothing() {
    let (supervisor, sandboxes) = table();
    for reason in [
        "sandbox_off",
        "paused",
        "lease",
        "stale_sandbox",
        "audience",
    ] {
        let policy = rules();
        *policy.open.lock().unwrap() = decision(false, reason);
        let key = key();
        let outcome = sandboxes.start(&policy, key, THREAD, &json!({})).await;
        assert_eq!(refused(outcome), reason);
        assert_eq!(
            sandboxes.sandbox(key).await.err(),
            Some(Unavailable::NotStarted)
        );
    }
    assert_eq!(supervisor.starts(), 0);
}

#[tokio::test]
async fn a_repeated_start_after_the_policy_changed_is_refused() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    *policy.open.lock().unwrap() = decision(false, "sandbox_off");
    let outcome = sandboxes.start(&policy, key, THREAD, &json!({})).await;
    assert_eq!(refused(outcome), "sandbox_off");
    assert_eq!(supervisor.starts(), 1);
}

#[tokio::test]
async fn tools_are_refused_before_start_and_after_stop() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    assert_eq!(
        sandboxes.sandbox(key).await.err(),
        Some(Unavailable::NotStarted)
    );
    assert_eq!(Unavailable::NotStarted.to_json()["reason"], "not_started");
    opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    assert!(sandboxes.sandbox(key).await.is_ok());
    assert_eq!(sandboxes.stop(key).await, StopOutcome::Stopped);
    assert_eq!(
        sandboxes.sandbox(key).await.err(),
        Some(Unavailable::Stopped)
    );
    // A stopped workspace is not started again in the same attempt.
    let outcome = sandboxes.start(&policy, key, THREAD, &json!({})).await;
    assert_eq!(refused(outcome), "stopped");
    assert_eq!(supervisor.starts(), 1);
    assert_eq!(supervisor.stops(), 1);
}

#[tokio::test]
async fn a_lost_lease_stops_the_next_operation_and_an_old_attempt_reaches_nothing() {
    let (_, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    // Every operation asks the gate again.
    *policy.allow.lock().unwrap() = decision(false, "lease");
    let report = run(&open, &policy, "op-1", "touch should-not-exist").await;
    assert!(
        matches!(&report.state, ExecState::Refused { reason } if reason.contains("lease")),
        "{:?}",
        report.state
    );
    // The same run under another lease token is another attempt.
    let reclaimed = Key {
        run: key.run,
        token: Uuid::new_v4(),
    };
    assert_eq!(
        sandboxes.sandbox(reclaimed).await.err(),
        Some(Unavailable::NotStarted)
    );
    assert_eq!(sandboxes.stop(reclaimed).await, StopOutcome::NotStarted);
    assert!(sandboxes.sandbox(key).await.is_ok());
}

#[tokio::test]
async fn concurrent_starts_in_one_attempt_boot_one_vm() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let empty = json!({});
    let starts = (0..8).map(|_| sandboxes.start(&policy, key, THREAD, &empty));
    let outcomes = futures_util::future::join_all(starts).await;
    let opens: Vec<(Arc<Open>, bool)> = outcomes.into_iter().map(opened).collect();
    assert_eq!(supervisor.starts(), 1);
    assert_eq!(opens.iter().filter(|(_, already)| !already).count(), 1);
    assert!(opens.iter().all(|(open, _)| Arc::ptr_eq(open, &opens[0].0)));
}

#[tokio::test]
async fn two_threads_get_separate_empty_workspaces() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let (a, b) = (key(), key());
    let other = Thread {
        channel: "C1",
        root: "1700000000.000200",
    };
    let empty = json!({});
    let (first, second) = tokio::join!(
        sandboxes.start(&policy, a, THREAD, &empty),
        sandboxes.start(&policy, b, other, &empty),
    );
    let ((first, _), (second, _)) = (opened(first), opened(second));
    assert_ne!(first.disk(), second.disk());
    assert_eq!(supervisor.starts(), 2);
    let wrote = run(&first, &policy, "op-1", "echo a > only-in-a").await;
    assert_eq!(wrote.state, ExecState::Exited { code: 0 });
    let looked = run(&second, &policy, "op-1", "ls -A").await;
    assert_eq!(looked.stdout.text, "");
    // Stopping one leaves the other running.
    assert_eq!(sandboxes.stop(a).await, StopOutcome::Stopped);
    assert!(sandboxes.sandbox(b).await.is_ok());
}

#[tokio::test]
async fn stop_is_idempotent() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    assert_eq!(sandboxes.stop(key).await, StopOutcome::NotStarted);
    opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    assert_eq!(sandboxes.stop(key).await, StopOutcome::Stopped);
    assert_eq!(sandboxes.stop(key).await, StopOutcome::AlreadyStopped);
    assert_eq!(sandboxes.stop(key).await, StopOutcome::AlreadyStopped);
    assert_eq!(supervisor.stops(), 1);
    assert_eq!(
        StopOutcome::AlreadyStopped.to_json()["status"],
        "already_stopped"
    );
}

#[tokio::test]
async fn a_failed_stop_is_retried_and_the_workspace_stays_closed() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    *supervisor.fail_stops.lock().unwrap() = 2;
    assert_eq!(sandboxes.stop(key).await, StopOutcome::Failed);
    assert_eq!(
        sandboxes.sandbox(key).await.err(),
        Some(Unavailable::Stopped)
    );
    assert_eq!(sandboxes.stop(key).await, StopOutcome::Failed);
    // The run ends: the stop is tried a third time and succeeds.
    assert_eq!(sandboxes.finish(key.run).await, 0);
    assert_eq!(supervisor.stops(), 3);
    assert!(supervisor.running.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_end_of_a_run_stops_every_attempt_and_forgets_it() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let first = key();
    let retry = Key {
        run: first.run,
        token: Uuid::new_v4(),
    };
    let unrelated = key();
    opened(sandboxes.start(&policy, first, THREAD, &json!({})).await);
    opened(sandboxes.start(&policy, retry, THREAD, &json!({})).await);
    opened(
        sandboxes
            .start(&policy, unrelated, THREAD, &json!({}))
            .await,
    );
    // Cancelled, revoked or expired: the worker finishes the run either way.
    assert_eq!(sandboxes.finish(first.run).await, 0);
    assert_eq!(supervisor.stops(), 2);
    for key in [first, retry] {
        assert_eq!(
            sandboxes.sandbox(key).await.err(),
            Some(Unavailable::NotStarted)
        );
    }
    assert!(sandboxes.sandbox(unrelated).await.is_ok());
    // Finishing again is harmless.
    assert_eq!(sandboxes.finish(first.run).await, 0);
    assert_eq!(supervisor.stops(), 2);
}

#[tokio::test]
async fn the_end_of_a_run_waits_for_a_start_in_progress() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let empty = json!({});
    let (started, failed) = tokio::join!(sandboxes.start(&policy, key, THREAD, &empty), async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        sandboxes.finish(key.run).await
    },);
    opened(started);
    assert_eq!(failed, 0);
    assert_eq!(supervisor.starts(), 1);
    assert_eq!(supervisor.stops(), 1);
}

#[tokio::test]
async fn a_failed_start_keeps_nothing_and_says_nothing_about_the_host() {
    let (supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    supervisor.fail_start.store(true, Ordering::SeqCst);
    let outcome = sandboxes.start(&policy, key, THREAD, &json!({})).await;
    let json = outcome.to_json();
    assert_eq!(json["status"], "failed");
    assert_eq!(json["reason"], "start_failed");
    assert!(!json.to_string().contains("/var/lib"), "{json}");
    assert_eq!(
        sandboxes.sandbox(key).await.err(),
        Some(Unavailable::NotStarted)
    );
    // A later start may try again.
    supervisor.fail_start.store(false, Ordering::SeqCst);
    opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
}

#[tokio::test]
async fn without_a_supervisor_nothing_starts() {
    let sandboxes = Sandboxes::default();
    assert!(!sandboxes.available());
    let policy = rules();
    let outcome = sandboxes.start(&policy, key(), THREAD, &json!({})).await;
    assert_eq!(refused(outcome), "unavailable");
    assert!(sandboxes.install(Arc::new(Supervisor::default())));
    assert!(!sandboxes.install(Arc::new(Supervisor::default())));
    assert!(sandboxes.available());
}

#[test]
fn every_refusal_has_a_hint() {
    for reason in [
        "repository_unavailable",
        "malformed_repository",
        "repository_metadata",
        "vm_selection",
        "unknown_argument",
        "invalid_arguments",
        "target_change",
        "not_started",
        "stopped",
        "start_failed",
        "stop_failed",
        "unavailable",
        "sandbox_off",
    ] {
        assert_ne!(hint(reason), hint("some_other_reason"), "{reason}");
    }
}

async fn background(open: &Open, gate: &dyn Gate, owner: &str, command: &str) -> String {
    let report = open
        .processes
        .shell(
            &open.session,
            gate,
            owner,
            OperationId::new(format!("bg-{}", Uuid::new_v4().simple())).unwrap(),
            &crate::sandbox::shell::ShellArgs {
                command: command.into(),
                workdir: None,
                background: Some(true),
                timeout: Some(60),
            },
            Duration::from_secs(60),
            std::future::pending(),
        )
        .await;
    match report.process_id.clone() {
        Some(id) => id,
        None => panic!("no process: {}", report.to_json()),
    }
}

async fn output(open: &Open, gate: &dyn Gate, owner: &str, id: &str) -> Value {
    open.processes
        .output(
            &open.session,
            gate,
            owner,
            &crate::sandbox::shell::ShellOutputArgs {
                process_id: id.into(),
                wait_ms: None,
                cursor: None,
            },
            Duration::from_secs(60),
            std::future::pending(),
        )
        .await
        .to_json()
}

#[tokio::test]
async fn stop_ends_the_shell_commands_still_running() {
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    let id = background(&open, &policy, "run-1", "sleep 30").await;
    assert_eq!(
        output(&open, &policy, "run-1", &id).await["state"],
        "running"
    );
    assert_eq!(sandboxes.stop(key).await, StopOutcome::Stopped);
    // The process table closed with the sandbox: the ID is gone for good.
    let after = output(&open, &policy, "run-1", &id).await;
    assert_eq!(after["state"], "refused", "{after}");
    assert_eq!(after["error"], "expired", "{after}");
    assert!(open.processes.is_closed());
}

#[tokio::test]
async fn the_end_of_a_run_ends_its_shell_commands() {
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    let id = background(&open, &policy, "run-1", "sleep 30").await;
    assert_eq!(sandboxes.finish(key.run).await, 0);
    assert!(open.processes.is_closed());
    assert_eq!(
        output(&open, &policy, "run-1", &id).await["error"],
        "expired"
    );
}

#[tokio::test]
async fn background_commands_run_through_the_shared_guest() {
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    let id = background(&open, &policy, "run-1", "echo ready").await;
    let mut state = Value::Null;
    let mut stdout = String::new();
    for _ in 0..50 {
        state = output(&open, &policy, "run-1", &id).await;
        stdout.push_str(state["stdout"]["text"].as_str().unwrap_or_default());
        if state["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state["state"], "completed", "{state}");
    assert_eq!(stdout, "ready\n", "{state}");
    // Another run cannot read it.
    let foreign = output(&open, &policy, "run-2", &id).await;
    assert_eq!(foreign["error"], "unknown_process", "{foreign}");
    sandboxes.stop(key).await;
}

async fn foreground(open: &Open, gate: &dyn Gate, owner: &str, command: &str) -> Value {
    open.processes
        .shell(
            &open.session,
            gate,
            owner,
            OperationId::new(format!("fg-{}", Uuid::new_v4().simple())).unwrap(),
            &crate::sandbox::shell::ShellArgs {
                command: command.into(),
                workdir: None,
                background: None,
                timeout: Some(30),
            },
            Duration::from_secs(60),
            std::future::pending(),
        )
        .await
        .to_json()
}

/// Waits until a background command ended without reporting it.
async fn until_ended(open: &Open) {
    for _ in 0..200 {
        if open.processes.has_unreported(&open.session).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no background command ended");
}

#[tokio::test]
async fn a_failing_build_is_reported_once_while_other_work_goes_on() {
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    let id = background(
        &open,
        &policy,
        "run-1",
        "echo building; sleep 0.3; echo 'error: expected one of ;' >&2; exit 2",
    )
    .await;
    // Other work runs meanwhile and is not held up.
    let other = foreground(&open, &policy, "run-1", "echo other task").await;
    assert_eq!(other["state"], "completed", "{other}");
    until_ended(&open).await;
    // Peeking reports nothing, so the notice still comes once.
    assert!(open.processes.has_unreported(&open.session).await);
    let ended = open.processes.poll_finished(&open.session).await;
    assert_eq!(ended.len(), 1, "{ended:?}");
    let notice = ended[0].to_json();
    assert_eq!(notice["process_id"], id.as_str());
    assert_eq!(notice["state"], "failed", "{notice}");
    assert_eq!(notice["exit_code"], 2, "{notice}");
    assert_eq!(notice["stdout_tail"], "building");
    assert!(
        notice["stderr_tail"]
            .as_str()
            .unwrap()
            .contains("expected one of")
    );
    assert_eq!(notice["untrusted"], true);
    // A delivery retry finds nothing new.
    assert!(open.processes.poll_finished(&open.session).await.is_empty());
    assert!(!open.processes.has_unreported(&open.session).await);
    sandboxes.stop(key).await;
}

#[tokio::test]
async fn a_noisy_command_reports_only_the_end_of_its_output() {
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    background(
        &open,
        &policy,
        "run-1",
        "seq 1 100000; printf '\\033[31mred\\n'",
    )
    .await;
    until_ended(&open).await;
    let ended = open.processes.poll_finished(&open.session).await;
    let tail = &ended[0].stdout_tail;
    assert!(
        tail.len() <= crate::sandbox::shell::NOTICE_TAIL as usize,
        "{tail}"
    );
    assert!(
        tail.ends_with("100000\n[31mred") || tail.ends_with("red"),
        "{tail}"
    );
    assert!(
        !tail.contains('\u{1b}'),
        "control characters are dropped: {tail:?}"
    );
    assert_eq!(ended[0].to_json()["state"], "completed");
    sandboxes.stop(key).await;
}

#[tokio::test]
async fn an_end_the_model_already_saw_is_not_reported_again() {
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    // Read to the end with shell_output.
    let read = background(&open, &policy, "run-1", "echo done").await;
    until_ended(&open).await;
    assert_eq!(
        output(&open, &policy, "run-1", &read).await["state"],
        "completed"
    );
    // Stopped with shell_stop.
    let stopped = background(&open, &policy, "run-1", "sleep 30").await;
    let stop = open
        .processes
        .stop(
            &open.session,
            &policy,
            "run-1",
            &crate::sandbox::shell::ShellStopArgs {
                process_id: stopped,
            },
        )
        .await
        .to_json();
    assert_eq!(stop["state"], "cancelled", "{stop}");
    assert!(open.processes.poll_finished(&open.session).await.is_empty());
    sandboxes.stop(key).await;
}

#[tokio::test]
async fn a_command_that_ends_after_teardown_is_never_reported() {
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    background(&open, &policy, "run-1", "sleep 0.5; echo late").await;
    assert_eq!(sandboxes.stop(key).await, StopOutcome::Stopped);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!open.processes.has_unreported(&open.session).await);
    assert!(open.processes.poll_finished(&open.session).await.is_empty());
}

// The former Quick Checks cases (`check_run` before PAS-4563), as scratch
// commands through `shell`. Data goes into a file first and the script reads
// it, so the data is never part of the script. These run against the real
// guest daemon in process; the VM's missing network card, which keeps a
// scratch run offline, is covered by the qualification suite on a KVM host.

/// Runs `command` in the foreground with a timeout in seconds.
async fn check(open: &Open, gate: &dyn Gate, command: &str, timeout: u64) -> Value {
    open.processes
        .shell(
            &open.session,
            gate,
            "run-1",
            OperationId::new(format!("check-{}", Uuid::new_v4().simple())).unwrap(),
            &crate::sandbox::shell::ShellArgs {
                command: command.into(),
                workdir: None,
                background: None,
                timeout: Some(timeout),
            },
            Duration::from_secs(60),
            std::future::pending(),
        )
        .await
        .to_json()
}

fn stdout(report: &Value) -> &str {
    report["stdout"]["text"].as_str().unwrap_or_default().trim()
}

fn has(tool: &str) -> bool {
    std::process::Command::new("sh")
        .args(["-c", &format!("command -v {tool}")])
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Writes `data` to `name` in the workspace with a quoted here-document, so
/// nothing in it is expanded or run.
async fn put(open: &Open, gate: &dyn Gate, name: &str, data: &str) {
    let report = check(
        open,
        gate,
        &format!("cat > {name} <<'HOOT_DATA'\n{data}\nHOOT_DATA"),
        10,
    )
    .await;
    assert_eq!(report["state"], "completed", "{report}");
}

#[tokio::test]
async fn scratch_checks_compute_from_inline_data_in_python_and_javascript() {
    if !has("python3") || !has("node") {
        return;
    }
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);
    // The workspace starts empty, with no repository in it.
    assert_eq!(stdout(&check(&open, &policy, "ls -A", 10).await), "");

    // Arithmetic.
    let sum = check(
        &open,
        &policy,
        "python3 -B -c 'print(round(1.5 + 2.25 * 4, 2))'",
        10,
    )
    .await;
    assert_eq!(
        (sum["state"].clone(), stdout(&sum)),
        (json!("completed"), "10.5")
    );
    let product = check(&open, &policy, "node -e 'console.log(21 * 2)'", 10).await;
    assert_eq!(stdout(&product), "42", "{product}");

    // JSON filtering, with a structured result compared as data.
    put(
        &open,
        &policy,
        "orders.json",
        r#"[{"id":1,"status":"paid","total":12.5},{"id":2,"status":"open","total":7},{"id":3,"status":"paid","total":30}]"#,
    )
    .await;
    let python = check(
        &open,
        &policy,
        "python3 -B -c 'import json; o = json.load(open(\"orders.json\")); p = [x for x in o if x[\"status\"] == \"paid\"]; print(json.dumps({\"ids\": [x[\"id\"] for x in p], \"total\": sum(x[\"total\"] for x in p)}))'",
        10,
    )
    .await;
    let got: Value = serde_json::from_str(stdout(&python)).expect("JSON from Python");
    assert_eq!(got, json!({"ids": [1, 3], "total": 42.5}));
    let node = check(
        &open,
        &policy,
        "node -e 'const o = require(\"./orders.json\"); console.log(JSON.stringify(o.filter(x => x.status === \"open\").map(x => x.id)))'",
        10,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(stdout(&node)).unwrap(),
        json!([2])
    );

    // A CSV summary.
    put(
        &open,
        &policy,
        "sales.csv",
        "region,units,price\nnorth,3,2.50\nsouth,5,1.25\nnorth,2,2.50",
    )
    .await;
    let summary = check(
        &open,
        &policy,
        "python3 -B -c 'import csv, collections; t = collections.Counter(); [t.update({r[\"region\"]: int(r[\"units\"]) * float(r[\"price\"])}) for r in csv.DictReader(open(\"sales.csv\"))]; print(\" \".join(f\"{k}={t[k]}\" for k in sorted(t)))'",
        10,
    )
    .await;
    assert_eq!(stdout(&summary), "north=12.5 south=6.25", "{summary}");
    sandboxes.stop(key).await;
}

#[tokio::test]
async fn scratch_checks_report_bad_input_timeouts_large_output_and_cancellation() {
    if !has("python3") {
        return;
    }
    let (_supervisor, sandboxes) = table();
    let policy = rules();
    let key = key();
    let (open, _) = opened(sandboxes.start(&policy, key, THREAD, &json!({})).await);

    // Invalid input fails with the interpreter's own error, as data.
    put(&open, &policy, "broken.json", "{\"total\": ").await;
    let bad = check(
        &open,
        &policy,
        "python3 -B -c 'import json; json.load(open(\"broken.json\"))'",
        10,
    )
    .await;
    assert_eq!(bad["state"], "failed", "{bad}");
    assert_eq!(bad["exit_code"], 1, "{bad}");
    assert!(
        bad["stderr"]["text"]
            .as_str()
            .unwrap()
            .contains("JSONDecodeError")
    );
    assert_eq!(bad["untrusted"], true);

    // An endless loop stops at its timeout.
    let started = std::time::Instant::now();
    let endless = check(&open, &policy, "python3 -B -c 'while True: pass'", 1).await;
    assert_eq!(endless["state"], "timed_out", "{endless}");
    assert!(started.elapsed() < Duration::from_secs(15));

    // Large output is bounded and says what it left out.
    let large = check(&open, &policy, "python3 -B -c 'print(\"x\" * 500000)'", 10).await;
    assert_eq!(large["state"], "completed", "{large}");
    assert!(large["stdout"]["omitted"].as_u64().unwrap() > 0, "{large}");
    assert!(large["stdout"]["text"].as_str().unwrap().len() < 64 * 1024);

    // A long check is cancelled and its process is gone.
    let id = background(
        &open,
        &policy,
        "run-1",
        "python3 -B -c 'import time; time.sleep(30)'",
    )
    .await;
    let stop = open
        .processes
        .stop(
            &open.session,
            &policy,
            "run-1",
            &crate::sandbox::shell::ShellStopArgs { process_id: id },
        )
        .await
        .to_json();
    assert_eq!(stop["state"], "cancelled", "{stop}");

    // The sandbox keeps serving after all of that.
    assert_eq!(stdout(&check(&open, &policy, "echo ok", 10).await), "ok");
    sandboxes.stop(key).await;
}

#[test]
fn repository_start_accepts_only_an_explicit_approved_target_shape() {
    let args =
        json!({"repository":"owner/project", "provider":"github", "revision":"a".repeat(40)});
    assert_eq!(parse(&args), Ok(Target::Repository));
    for args in [
        json!({"repository":"owner/project", "branch":"main"}),
        json!({"repository":"owner/project", "revision":"main"}),
        json!({"repository":"owner/project", "provider":"https://example.test"}),
        json!({"repository":"owner/project", "token":"token"}),
        json!({"revision":"a".repeat(40)}),
    ] {
        assert!(parse(&args).is_err());
    }
}

#[test]
fn runtime_requests_apply_only_to_scratch() {
    assert_eq!(
        parse(&json!({"tools":{"node":"24","bun":"1.4.4"}})),
        Ok(Target::Scratch)
    );
    for args in [
        json!({"tools":{"node":24}}),
        json!({"tools":{"node":"24"},"repository":"acme/project"}),
        json!({"tools":{"node":"24"},"disk":"host"}),
        json!({"tools":{"node":"24"},"extra":true}),
    ] {
        assert!(parse(&args).is_err());
    }
}
