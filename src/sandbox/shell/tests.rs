//! `shell`, `shell_output` and `shell_stop` against the real guest daemon,
//! served in process over an in-memory stream that stands in for the
//! virtio-serial port, as in the `ops` tests. The daemon runs commands as the
//! test's own user in a temporary workspace.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use hoot_guestd::{Daemon, DaemonConfig};
use hoot_sandbox_protocol::client::{ClientConfig, ClientError, GuestClient};
use hoot_sandbox_protocol::{CommandSpec, GuestLimits, JobId, OperationId, PollResult};

use super::super::ops::{Gate, Guest, GuestRun, Session};
use super::super::policy::{Action, Decision};
use super::*;

fn workspace() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hoot-sandbox-shell-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn client(dir: &Path) -> GuestClient {
    let daemon = Daemon::new(DaemonConfig {
        workspace: dir.to_path_buf(),
        home: None,
        run_as: None,
        limits: GuestLimits {
            max_output_limit: 1 << 20,
            max_timeout_ms: 300_000,
            max_concurrent: 4,
        },
        max_retained_ops: 32,
        max_remembered_ops: 64,
        kill_grace: Duration::from_millis(300),
    });
    let (host, end) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move { daemon.serve(end).await });
    GuestClient::connect(host, JobId::new("job-1").unwrap(), ClientConfig::default())
        .await
        .unwrap()
}

/// The real daemon, counting what reached it.
struct Counted {
    client: GuestClient,
    dir: PathBuf,
    starts: AtomicUsize,
    polls: AtomicUsize,
    cancels: AtomicUsize,
}

#[async_trait]
impl Guest for Counted {
    fn limits(&self) -> GuestLimits {
        self.client.info().limits
    }

    async fn start(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<Box<dyn GuestRun>, ClientError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Guest::start(&self.client, op, rerun_of, command).await
    }

    async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        Guest::cancel(&self.client, op).await
    }

    async fn start_detached(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<bool, ClientError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Guest::start_detached(&self.client, op, rerun_of, command).await
    }

    async fn poll(
        &self,
        op: OperationId,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, ClientError> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        Guest::poll(&self.client, op, stdout_offset, stderr_offset, max_bytes).await
    }
}

impl Counted {
    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    fn polls(&self) -> usize {
        self.polls.load(Ordering::SeqCst)
    }

    fn cancels(&self) -> usize {
        self.cancels.load(Ordering::SeqCst)
    }
}

async fn sandbox() -> Session<Counted> {
    let dir = workspace();
    Session::new(Counted {
        client: client(&dir).await,
        dir,
        starts: AtomicUsize::new(0),
        polls: AtomicUsize::new(0),
        cancels: AtomicUsize::new(0),
    })
}

struct Allow {
    allowed: bool,
    asked: AtomicUsize,
}

fn allow() -> Allow {
    Allow {
        allowed: true,
        asked: AtomicUsize::new(0),
    }
}

fn deny() -> Allow {
    Allow {
        allowed: false,
        asked: AtomicUsize::new(0),
    }
}

#[async_trait]
impl Gate for Allow {
    async fn allow(&self, _action: Action) -> Decision {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Decision {
            allowed: self.allowed,
            reason: if self.allowed {
                "allowed"
            } else {
                "sandbox_disabled"
            },
        }
    }
}

const RUN: &str = "run-a";
const BUDGET: Duration = Duration::from_secs(600);

fn op(name: &str) -> OperationId {
    OperationId::new(name).unwrap()
}

fn fg(command: &str) -> ShellArgs {
    ShellArgs {
        command: command.into(),
        workdir: None,
        background: None,
        timeout: None,
    }
}

fn bg(command: &str) -> ShellArgs {
    ShellArgs {
        background: Some(true),
        ..fg(command)
    }
}

fn read(id: &str, wait_ms: u64, cursor: Option<&str>) -> ShellOutputArgs {
    ShellOutputArgs {
        process_id: id.into(),
        wait_ms: Some(wait_ms),
        cursor: cursor.map(str::to_owned),
    }
}

fn stop(id: &str) -> ShellStopArgs {
    ShellStopArgs {
        process_id: id.into(),
    }
}

fn never() -> std::future::Pending<()> {
    std::future::pending()
}

fn refusal_of(state: &ShellState) -> &'static str {
    match state {
        ShellState::Refused { error, .. } => error,
        other => panic!("not refused: {other:?}"),
    }
}

/// Reads a process until it ends, collecting its stdout pages.
async fn drain<G: Guest>(
    processes: &Processes,
    session: &Session<G>,
    id: &str,
) -> (ShellState, String, Vec<String>) {
    let mut text = String::new();
    let mut pages = Vec::new();
    for _ in 0..100 {
        let report = processes
            .output(
                session,
                &allow(),
                RUN,
                &read(id, 5000, None),
                BUDGET,
                never(),
            )
            .await;
        if !report.stdout.text.is_empty() {
            pages.push(report.stdout.text.clone());
        }
        text.push_str(&report.stdout.text);
        if report.state != ShellState::Running && !report.more {
            return (report.state, text, pages);
        }
    }
    panic!("the process did not end");
}

#[tokio::test]
async fn a_foreground_command_succeeds() {
    let session = sandbox().await;
    let processes = Processes::new();
    let gate = allow();
    let report = processes
        .shell(
            &session,
            &gate,
            RUN,
            op("op-1"),
            &fg("echo hello; echo oops >&2"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.state, ShellState::Completed { exit_code: 0 });
    assert_eq!(report.stdout.text, "hello\n");
    assert_eq!(report.stderr.text, "oops\n");
    assert_eq!(report.process_id, None);
    assert_eq!(report.timeout_ms, DEFAULT_TIMEOUT_SECS * 1000);
    assert!(!report.replay && !report.background);
    let json = report.to_json();
    assert_eq!(json["untrusted"], true);
    assert_eq!(json["state"], "completed");
    assert_eq!(json["exit_code"], 0);
    assert!(json.get("process_id").is_none());
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    // A completed foreground command is not announced again.
    assert!(processes.poll_finished(&session).await.is_empty());
}

#[tokio::test]
async fn a_non_zero_exit_is_a_failure_with_its_code() {
    let session = sandbox().await;
    let processes = Processes::new();
    let report = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &fg("echo failing >&2; exit 3"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(
        report.state,
        ShellState::Failed {
            exit_code: Some(3),
            signal: None,
            reason: None
        }
    );
    assert_eq!(report.stderr.text, "failing\n");
    assert_eq!(report.to_json()["exit_code"], 3);
}

/// Real work may take long: a call can ask for up to an hour, and a command
/// without a timeout still ends after two minutes.
#[tokio::test]
async fn a_long_command_needs_its_own_timeout() {
    let guest_allows = 60 * 60 * 1000;
    let limits = GuestLimits {
        max_timeout_ms: guest_allows,
        ..sandbox().await.guest().limits()
    };
    let hours = |n: u64| Duration::from_secs(n * 60 * 60);
    let run = |timeout, budget| command_timeout(timeout, budget, &limits);
    assert_eq!(run(None, hours(2)), 120_000);
    assert_eq!(run(Some(3000), hours(2)), 3_000_000);
    assert_eq!(run(Some(9000), hours(2)), guest_allows);
    assert_eq!(run(Some(3000), Duration::from_secs(90)), 90_000);
}

#[tokio::test]
async fn a_foreground_command_times_out_within_the_budget() {
    let session = sandbox().await;
    let processes = Processes::new();
    let mut args = fg("echo started; sleep 30");
    args.timeout = Some(60);
    let report = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &args,
            Duration::from_millis(1500),
            never(),
        )
        .await;
    assert_eq!(report.state, ShellState::TimedOut);
    assert_eq!(report.timeout_ms, 1500);
    assert_eq!(report.stdout.text, "started\n");
    assert!(report.elapsed_ms < 10_000);
}

#[tokio::test]
async fn cancelling_the_run_stops_a_foreground_command() {
    let session = sandbox().await;
    let processes = Processes::new();
    let report = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &fg("echo waiting; sleep 30"),
            BUDGET,
            tokio::time::sleep(Duration::from_millis(500)),
        )
        .await;
    assert_eq!(report.state, ShellState::Cancelled);
    assert_eq!(report.stdout.text, "waiting\n");
}

#[tokio::test]
async fn noisy_output_keeps_its_start_and_end() {
    let session = sandbox().await;
    let processes = Processes::new();
    let report = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &fg(
                "echo FIRST; head -c 100000 /dev/zero | tr '\\0' x; echo; echo LAST; \
                 printf 'a\\033[2Jb\\n' >&2",
            ),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.state, ShellState::Completed { exit_code: 0 });
    let text = &report.stdout.text;
    assert!(text.starts_with("FIRST\n"));
    assert!(text.ends_with("LAST\n"));
    assert!(text.contains("bytes omitted"));
    assert!(text.len() < ops::SHOWN_HEAD + ops::SHOWN_TAIL + 200);
    assert_eq!(report.stdout.bytes, 100_012);
    assert!(report.stdout.omitted > 0);
    assert_eq!(report.stderr.text, "a[2Jb\n");
    let id = report.process_id.expect("a cut result can still be read");
    let page = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&id, 0, report.cursor.as_deref()),
            BUDGET,
            never(),
        )
        .await;
    assert!(page.stdout.text.starts_with("FIRST\nxxx"));
}

#[tokio::test]
async fn a_long_source_listing_comes_back_whole() {
    let session = sandbox().await;
    let report = Processes::new()
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &fg("head -c 40000 /dev/zero | tr '\\0' x"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.stdout.omitted, 0);
    assert_eq!(report.stdout.text.len(), 40_000);
}

#[tokio::test]
async fn a_background_command_is_read_incrementally() {
    let session = sandbox().await;
    let processes = Processes::new();
    let report = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &bg("echo one; sleep 1; echo two; sleep 1; echo three"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.state, ShellState::Running);
    assert!(report.background);
    let id = report.process_id.clone().unwrap();
    assert!(id.starts_with("proc_") && id.len() == 37, "{id}");
    assert!(report.elapsed_ms < 1000);
    assert!(report.remaining_ms.unwrap() > 100_000);
    assert_eq!(report.to_json()["state"], "running");

    let first = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&id, 5000, None),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(first.state, ShellState::Running);
    assert_eq!(first.stdout.text, "one\n");
    assert_eq!(first.stdout.offset, 0);
    assert_eq!(first.cursor.as_deref(), Some("4:0"));
    assert_eq!(first.to_json()["untrusted"], true);

    // From the returned cursor, only the new output.
    let second = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&id, 5000, first.cursor.as_deref()),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(second.stdout.text, "two\n");
    assert_eq!(second.stdout.offset, 4);

    let (state, rest, _) = drain(&processes, &session, &id).await;
    assert_eq!(state, ShellState::Completed { exit_code: 0 });
    assert_eq!(rest, "three\n");

    // A cursor from the start reads it all again without running anything.
    let again = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&id, 0, Some("0:0")),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(again.stdout.text, "one\ntwo\nthree\n");
    assert_eq!(again.state, ShellState::Completed { exit_code: 0 });
    assert!(!again.more);
    assert_eq!(session.guest().starts(), 1);

    let bad = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&id, 0, Some("x")),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&bad.state), refusal::INVALID_ARGUMENTS);
    let past = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&id, 0, Some("999:0")),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&past.state), refusal::INVALID_ARGUMENTS);
}

#[tokio::test]
async fn long_output_comes_in_pages() {
    let session = sandbox().await;
    let processes = Processes::new();
    let report = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &bg("head -c 60000 /dev/zero | tr '\\0' y"),
            BUDGET,
            never(),
        )
        .await;
    let id = report.process_id.unwrap();
    let (state, text, pages) = drain(&processes, &session, &id).await;
    assert_eq!(state, ShellState::Completed { exit_code: 0 });
    assert_eq!(text.len(), 60_000);
    assert!(pages.len() >= 3);
    assert!(pages.iter().all(|page| page.len() <= OUTPUT_PAGE));
}

#[test]
fn pages_end_on_whole_characters() {
    let text = "aé".as_bytes();
    assert_eq!(whole_chars(text), 3);
    assert_eq!(whole_chars(&text[..2]), 1);
    assert_eq!(whole_chars(b"a\xff"), 2);
    assert_eq!(parse_cursor("12:0"), Some([12, 0]));
    for bad in ["", ":", "1:", "-1:0", "1:2:3", "+1:0", "1 :0"] {
        assert_eq!(parse_cursor(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn an_elapsed_initial_wait_returns_a_process_id() {
    let session = sandbox().await;
    let processes = Processes {
        foreground_wait: Duration::from_millis(500),
        ..Processes::new()
    };
    let mut args = fg("echo started; sleep 2; echo done");
    args.timeout = Some(10);
    let report = processes
        .shell(&session, &allow(), RUN, op("op-1"), &args, BUDGET, never())
        .await;
    assert_eq!(report.state, ShellState::Running);
    assert!(!report.background);
    assert_eq!(report.stdout.text, "started\n");
    assert_eq!(report.timeout_ms, 10_000);
    assert_eq!(report.cursor.as_deref(), Some("8:0"));
    let id = report.process_id.unwrap();
    let (state, rest, _) = drain(&processes, &session, &id).await;
    assert_eq!(state, ShellState::Completed { exit_code: 0 });
    assert_eq!(rest, "done\n");
    assert_eq!(session.guest().starts(), 1);
}

#[tokio::test]
async fn reading_output_never_reruns_or_extends_a_command() {
    let session = sandbox().await;
    let processes = Processes::new();
    let mut args = bg("echo ran >> runs.txt; echo started; sleep 30");
    args.timeout = Some(2);
    let report = processes
        .shell(&session, &allow(), RUN, op("op-1"), &args, BUDGET, never())
        .await;
    let id = report.process_id.unwrap();
    let begun = std::time::Instant::now();
    let mut last = ShellState::Running;
    for _ in 0..20 {
        let report = processes
            .output(
                &session,
                &allow(),
                RUN,
                &read(&id, 1000, None),
                BUDGET,
                never(),
            )
            .await;
        last = report.state;
        if last != ShellState::Running {
            break;
        }
    }
    assert_eq!(last, ShellState::TimedOut);
    assert!(begun.elapsed() < Duration::from_secs(5));
    let runs = std::fs::read_to_string(session.guest().dir.join("runs.txt")).unwrap();
    assert_eq!(runs, "ran\n");
    assert_eq!(session.guest().starts(), 1);
}

#[tokio::test]
async fn stopping_a_process_stops_only_its_tree() {
    let session = sandbox().await;
    let processes = Processes::new();
    let dir = session.guest().dir.clone();
    let first = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &bg("(sleep 2; touch first-child) & echo waiting; sleep 30"),
            BUDGET,
            never(),
        )
        .await;
    let second = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-2"),
            &bg("(sleep 2; touch second-child) & sleep 3; echo second done"),
            BUDGET,
            never(),
        )
        .await;
    let first = first.process_id.unwrap();
    let second = second.process_id.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let stopped = processes.stop(&session, &allow(), RUN, &stop(&first)).await;
    assert!(stopped.stopped);
    assert_eq!(stopped.state, ShellState::Cancelled);
    assert_eq!(stopped.to_json()["state"], "cancelled");

    let (state, text, _) = drain(&processes, &session, &second).await;
    assert_eq!(state, ShellState::Completed { exit_code: 0 });
    assert_eq!(text, "second done\n");
    assert!(dir.join("second-child").exists());
    assert!(!dir.join("first-child").exists(), "a descendant survived");

    // Stopping it again reports its end and stops nothing.
    let again = processes.stop(&session, &allow(), RUN, &stop(&first)).await;
    assert!(!again.stopped);
    assert_eq!(again.state, ShellState::Cancelled);
    // Its output is still there to read.
    let output = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&first, 0, None),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(output.stdout.text, "waiting\n");
    assert_eq!(output.state, ShellState::Cancelled);
}

#[tokio::test]
async fn another_runs_process_ids_are_refused() {
    let session = sandbox().await;
    let processes = Processes::new();
    let report = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &bg("echo secret; sleep 30"),
            BUDGET,
            never(),
        )
        .await;
    let id = report.process_id.unwrap();
    let polls = session.guest().polls();

    let read_other = processes
        .output(
            &session,
            &allow(),
            "run-b",
            &read(&id, 0, None),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&read_other.state), refusal::UNKNOWN_PROCESS);
    assert_eq!(read_other.stdout.text, "");
    let stop_other = processes
        .stop(&session, &allow(), "run-b", &stop(&id))
        .await;
    assert_eq!(refusal_of(&stop_other.state), refusal::UNKNOWN_PROCESS);
    assert!(!stop_other.stopped);
    for guess in ["op-1", "proc_00000000000000000000000000000000", "../x"] {
        let report = processes
            .output(
                &session,
                &allow(),
                RUN,
                &read(guess, 0, None),
                BUDGET,
                never(),
            )
            .await;
        assert_eq!(
            refusal_of(&report.state),
            refusal::UNKNOWN_PROCESS,
            "{guess}"
        );
    }
    // Another run cannot take over the operation ID either.
    let taken = processes
        .shell(
            &session,
            &allow(),
            "run-b",
            op("op-1"),
            &bg("echo secret; sleep 30"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&taken.state), refusal::CONFLICT);
    assert_eq!(session.guest().polls(), polls);
    assert_eq!(session.guest().starts(), 1);

    // The owner's process kept running.
    let own = processes
        .output(
            &session,
            &allow(),
            RUN,
            &read(&id, 1000, None),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(own.state, ShellState::Running);
    assert_eq!(own.stdout.text, "secret\n");
    processes.close_all(&session).await;
}

#[tokio::test]
async fn closing_stops_every_process_and_expires_their_ids() {
    let session = sandbox().await;
    let processes = Processes::new();
    let dir = session.guest().dir.clone();
    let mut ids = Vec::new();
    for (index, name) in ["a", "b"].into_iter().enumerate() {
        let report = processes
            .shell(
                &session,
                &allow(),
                RUN,
                op(&format!("op-{index}")),
                &bg(&format!("(sleep 2; touch {name}-child) & sleep 30")),
                BUDGET,
                never(),
            )
            .await;
        ids.push(report.process_id.unwrap());
    }
    let done = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-done"),
            &fg("true"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(done.state, ShellState::Completed { exit_code: 0 });

    assert_eq!(processes.close_all(&session).await, 2);
    assert!(processes.is_closed());
    for id in &ids {
        let output = processes
            .output(&session, &allow(), RUN, &read(id, 0, None), BUDGET, never())
            .await;
        assert_eq!(refusal_of(&output.state), refusal::EXPIRED);
        let stopped = processes.stop(&session, &allow(), RUN, &stop(id)).await;
        assert_eq!(refusal_of(&stopped.state), refusal::EXPIRED);
    }
    let late = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-late"),
            &fg("true"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&late.state), refusal::CLOSED);
    assert!(processes.poll_finished(&session).await.is_empty());

    // The guest stopped both, with their children.
    for index in 0..2 {
        let mut finished = None;
        for _ in 0..50 {
            let result = session
                .guest()
                .client
                .poll(op(&format!("op-{index}")), 0, 0, 0)
                .await
                .unwrap();
            if let Some(end) = result.finished {
                finished = Some(end);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(finished.unwrap().outcome, Outcome::Cancelled);
    }
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!dir.join("a-child").exists() && !dir.join("b-child").exists());
}

#[tokio::test]
async fn a_denied_gate_reaches_no_guest() {
    let session = sandbox().await;
    let processes = Processes::new();
    let gate = deny();
    let report = processes
        .shell(
            &session,
            &gate,
            RUN,
            op("op-1"),
            &bg("touch ran"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&report.state), refusal::NOT_ALLOWED);
    assert_eq!(report.process_id, None);
    assert_eq!(session.guest().starts(), 0);

    let started = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-2"),
            &bg("sleep 30"),
            BUDGET,
            never(),
        )
        .await;
    let id = started.process_id.unwrap();
    let polls = session.guest().polls();
    let cancels = session.guest().cancels();
    let output = processes
        .output(
            &session,
            &gate,
            RUN,
            &read(&id, 1000, None),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&output.state), refusal::NOT_ALLOWED);
    let stopped = processes.stop(&session, &gate, RUN, &stop(&id)).await;
    assert_eq!(refusal_of(&stopped.state), refusal::NOT_ALLOWED);
    assert_eq!(session.guest().polls(), polls);
    assert_eq!(session.guest().cancels(), cancels);
    assert_eq!(gate.asked.load(Ordering::SeqCst), 3);
    assert!(!session.guest().dir.join("ran").exists());
    // Closing needs no gate.
    assert_eq!(processes.close_all(&session).await, 1);
}

#[tokio::test]
async fn bad_arguments_reach_no_guest() {
    let session = sandbox().await;
    let processes = Processes::new();
    let gate = allow();
    let mut args = fg("pwd");
    for bad in ["/etc", "../x", "a/../.."] {
        args.workdir = Some(bad.into());
        let report = processes
            .shell(&session, &gate, RUN, op("op-1"), &args, BUDGET, never())
            .await;
        assert_eq!(
            refusal_of(&report.state),
            refusal::INVALID_ARGUMENTS,
            "{bad}"
        );
    }
    for command in ["", "  ", "echo \0"] {
        let report = processes
            .shell(
                &session,
                &gate,
                RUN,
                op("op-1"),
                &fg(command),
                BUDGET,
                never(),
            )
            .await;
        assert_eq!(refusal_of(&report.state), refusal::INVALID_ARGUMENTS);
    }
    let report = processes
        .shell(
            &session,
            &gate,
            RUN,
            op("op-1"),
            &fg("true"),
            Duration::from_millis(10),
            never(),
        )
        .await;
    assert_eq!(refusal_of(&report.state), refusal::NO_BUDGET);
    assert_eq!(gate.asked.load(Ordering::SeqCst), 0);
    assert_eq!(session.guest().starts(), 0);

    std::fs::create_dir(session.guest().dir.join("sub")).unwrap();
    args.workdir = Some("sub".into());
    let report = processes
        .shell(&session, &gate, RUN, op("op-1"), &args, BUDGET, never())
        .await;
    assert!(report.stdout.text.trim_end().ends_with("/sub"));
    for (number, here) in [".", "./sub"].into_iter().enumerate() {
        args.workdir = Some(here.into());
        let id = op(&format!("op-{}", number + 2));
        let report = processes
            .shell(&session, &gate, RUN, id, &args, BUDGET, never())
            .await;
        assert_eq!(
            report.state,
            ShellState::Completed { exit_code: 0 },
            "{here}"
        );
    }
}

#[tokio::test]
async fn a_retry_with_the_same_operation_id_does_not_rerun() {
    let session = sandbox().await;
    let processes = Processes::new();
    let args = fg("echo x >> count.txt; echo hi");
    let first = processes
        .shell(&session, &allow(), RUN, op("op-1"), &args, BUDGET, never())
        .await;
    let second = processes
        .shell(&session, &allow(), RUN, op("op-1"), &args, BUDGET, never())
        .await;
    assert_eq!(first.state, ShellState::Completed { exit_code: 0 });
    assert!(!first.replay);
    assert!(second.replay);
    assert_eq!(second.state, first.state);
    assert_eq!(second.stdout.text, "hi\n");
    let count = std::fs::read_to_string(session.guest().dir.join("count.txt")).unwrap();
    assert_eq!(count, "x\n");

    // A background retry gets the same process ID.
    let args = bg("echo y >> bg.txt; sleep 30");
    let first = processes
        .shell(&session, &allow(), RUN, op("op-2"), &args, BUDGET, never())
        .await;
    let second = processes
        .shell(&session, &allow(), RUN, op("op-2"), &args, BUDGET, never())
        .await;
    assert!(second.replay);
    assert!(first.process_id.is_some());
    assert_eq!(first.process_id, second.process_id);

    // The same ID with other arguments is refused before the guest.
    let starts = session.guest().starts();
    let conflict = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-2"),
            &bg("echo other"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(refusal_of(&conflict.state), refusal::CONFLICT);
    assert_eq!(session.guest().starts(), starts);

    // A new ID with the same arguments is a deliberate rerun.
    let rerun = processes
        .shell(&session, &allow(), RUN, op("op-3"), &args, BUDGET, never())
        .await;
    assert_eq!(rerun.rerun_of.as_deref(), Some("op-2"));
    assert_eq!(rerun.state, ShellState::Running);
    assert_ne!(rerun.process_id, first.process_id);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let runs = std::fs::read_to_string(session.guest().dir.join("bg.txt")).unwrap();
    assert_eq!(runs, "y\ny\n");
    processes.close_all(&session).await;
}

#[tokio::test]
async fn finished_processes_are_announced_once() {
    let session = sandbox().await;
    let processes = Processes::new();
    let quiet = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-1"),
            &bg("exit 4"),
            BUDGET,
            never(),
        )
        .await
        .process_id
        .unwrap();
    let watched = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-2"),
            &bg("echo seen"),
            BUDGET,
            never(),
        )
        .await
        .process_id
        .unwrap();
    let running = processes
        .shell(
            &session,
            &allow(),
            RUN,
            op("op-3"),
            &bg("sleep 30"),
            BUDGET,
            never(),
        )
        .await
        .process_id
        .unwrap();
    // The model reads the end of one itself.
    let (state, _, _) = drain(&processes, &session, &watched).await;
    assert_eq!(state, ShellState::Completed { exit_code: 0 });
    tokio::time::sleep(Duration::from_millis(300)).await;

    let ended = processes.poll_finished(&session).await;
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].process_id, quiet);
    assert_eq!(ended[0].owner, RUN);
    assert_eq!(ended[0].command, "exit 4");
    assert_eq!(
        ended[0].state,
        ShellState::Failed {
            exit_code: Some(4),
            signal: None,
            reason: None
        }
    );
    assert_eq!(ended[0].to_json()["untrusted"], true);
    assert!(processes.poll_finished(&session).await.is_empty());

    // Stopped through the tool, so the model already knows.
    processes
        .stop(&session, &allow(), RUN, &stop(&running))
        .await;
    assert!(processes.poll_finished(&session).await.is_empty());
}

/// A free loopback port, released for the guest to take.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn has_python() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// In process the guest daemon shares the test host's network namespace,
/// so use an ephemeral port. Qualification runs the same scenario on 3000
/// inside the VM, where it also checks isolation.
#[tokio::test]
async fn a_loopback_web_server_serves_another_command_and_closes() {
    if !has_python() {
        eprintln!("skipped: python3 is not installed");
        return;
    }
    let session = sandbox().await;
    let port = free_port();
    check_loopback(&session, port, || {}).await;
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
}

/// The server is a child of the shell. A terminal shell result alone would
/// not prove that its child released the socket.
pub(in crate::sandbox) async fn check_loopback<G: Guest>(
    session: &Session<G>,
    port: u16,
    while_serving: impl FnOnce(),
) {
    let processes = Processes::new();
    let gate = allow();
    let run = async |name: &str, args: ShellArgs| {
        processes
            .shell(session, &gate, RUN, op(name), &args, BUDGET, never())
            .await
    };
    let serve = format!("python3 -m http.server {port} --bind 127.0.0.1");
    let server = bg(&format!(
        "echo '<h1>Scratch</h1>' > index.html || exit 1\n{serve} & wait \"$!\""
    ));
    let fetch = fg(&format!(
        r#"python3 - <<'PY'
import http.client, time
deadline = time.monotonic() + 5
while True:
    conn = http.client.HTTPConnection("127.0.0.1", {port}, timeout=2)
    try:
        conn.request("GET", "/index.html")
        response = conn.getresponse()
        assert response.status == 200, response.status
        print(response.read().decode().strip())
        break
    except ConnectionRefusedError:
        if time.monotonic() >= deadline:
            raise
        time.sleep(0.05)
    finally:
        conn.close()
PY"#
    ));
    let closed = fg(&format!(
        "python3 -c 'import socket, errno; s = socket.socket(); s.settimeout(2); \
         assert s.connect_ex((\"127.0.0.1\", {port})) == errno.ECONNREFUSED'"
    ));

    let started = run("server", server.clone()).await;
    assert_eq!(started.state, ShellState::Running, "{started:?}");
    let id = started.process_id.unwrap();
    let page = run("ready", fetch.clone()).await;
    let log = processes
        .output(session, &gate, RUN, &read(&id, 1000, None), BUDGET, never())
        .await;
    assert_eq!(
        page.state,
        ShellState::Completed { exit_code: 0 },
        "{page:?} {log:?}"
    );
    assert_eq!(page.stdout.text, "<h1>Scratch</h1>\n");
    assert!(log.stderr.text.contains("GET /index.html"), "{log:?}");
    while_serving();

    // A second bind must fail without replacing or stopping the original.
    let conflict = run("conflict", fg(&serve)).await;
    assert!(
        matches!(conflict.state, ShellState::Failed { .. }),
        "{conflict:?}"
    );
    assert!(
        conflict.stderr.text.contains("Address already in use"),
        "{conflict:?}"
    );
    let stopped = processes.stop(session, &gate, RUN, &stop(&id)).await;
    assert!(stopped.stopped);
    assert_eq!(stopped.state, ShellState::Cancelled);
    let check = run("closed", closed.clone()).await;
    assert_eq!(
        check.state,
        ShellState::Completed { exit_code: 0 },
        "{check:?}"
    );

    // The same port can immediately be reused. This time leave the server
    // running until the guest's command deadline kills the process group.
    let timed = run(
        "restart",
        ShellArgs {
            timeout: Some(3),
            ..server
        },
    )
    .await;
    let id = timed.process_id.unwrap();
    let page = run("recheck", fetch).await;
    assert_eq!(
        page.state,
        ShellState::Completed { exit_code: 0 },
        "{page:?}"
    );
    assert_eq!(page.stdout.text, "<h1>Scratch</h1>\n");
    let (state, _, _) = drain(&processes, session, &id).await;
    assert_eq!(state, ShellState::TimedOut);
    let check = run("timeout-closed", closed).await;
    assert_eq!(
        check.state,
        ShellState::Completed { exit_code: 0 },
        "{check:?}"
    );
}
