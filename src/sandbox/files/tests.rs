//! The file tools against the real guest daemon, served in process over an
//! in-memory stream, with the daemon's real edit and file helpers run in
//! process, since the guest image's helper binary is not on the host.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use hoot_guestd::{Daemon, DaemonConfig};
use hoot_sandbox_protocol::client::{ClientConfig, ClientError, ExecEvent, GuestClient};
use hoot_sandbox_protocol::edit::{ChangeAction, EDIT_COMMAND};
use hoot_sandbox_protocol::fs::{MAX_GREP_MATCHES, MAX_READ_LINES};
use hoot_sandbox_protocol::{
    CommandSpec, Finished, GuestLimits, JobId, OperationId, Outcome, StreamKind, StreamSummary,
};

use super::*;
use crate::sandbox::ops::{EditChangeArgs, ExecArgs, ExecState, GuestRun, HunkArgs};
use crate::sandbox::policy::Decision;

fn workspace() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hoot-sandbox-files-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn daemon_client(dir: &Path) -> GuestClient {
    let daemon = Daemon::new(DaemonConfig {
        workspace: dir.to_path_buf(),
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
    GuestClient::connect(host, JobId::new("job-1").unwrap(), ClientConfig::default())
        .await
        .unwrap()
}

struct Canned {
    events: std::vec::IntoIter<ExecEvent>,
    replay: bool,
}

#[async_trait]
impl GuestRun for Canned {
    fn replay(&self) -> bool {
        self.replay
    }

    async fn next(&mut self) -> Result<Option<ExecEvent>, ClientError> {
        Ok(self.events.next())
    }
}

fn finished(op: &OperationId, code: i32, stdout: &[u8]) -> Vec<ExecEvent> {
    let summary = |n: usize| StreamSummary {
        retained: n as u64,
        total: n as u64,
        truncated: false,
    };
    // Split the output the way the guest's chunks would.
    let mut events: Vec<ExecEvent> = stdout
        .chunks(16 * 1024)
        .map(|chunk| ExecEvent::Output {
            stream: StreamKind::Stdout,
            data: chunk.to_vec(),
        })
        .collect();
    events.push(ExecEvent::Finished(Finished {
        op: op.clone(),
        outcome: Outcome::Exited { code },
        elapsed_ms: 1,
        stdout: summary(stdout.len()),
        stderr: summary(0),
    }));
    events
}

/// The real daemon for shell commands, and the daemon's helpers in process.
/// Counts what reached the guest and replays a helper's answer for an
/// operation ID it has seen, like the daemon does.
struct Sandbox {
    client: GuestClient,
    dir: PathBuf,
    starts: AtomicUsize,
    helpers: AtomicUsize,
    answers: StdMutex<HashMap<OperationId, (i32, Vec<u8>)>>,
}

#[async_trait]
impl Guest for Sandbox {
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
        if command.argv[0] != EDIT_HELPER {
            return Guest::start(&self.client, op, rerun_of, command).await;
        }
        assert_eq!(command.argv[2..4], ["--workspace", GUEST_WORKSPACE]);
        if let Some((code, text)) = self.answers.lock().unwrap().get(&op).cloned() {
            return Ok(Box::new(Canned {
                events: finished(&op, code, &text).into_iter(),
                replay: true,
            }));
        }
        self.helpers.fetch_add(1, Ordering::SeqCst);
        let (code, text) = match command.argv[1].as_str() {
            EDIT_COMMAND => {
                let outcome = hoot_guestd::edit::run(&self.dir, &command.argv[4]);
                (
                    hoot_guestd::edit::exit_code(&outcome),
                    serde_json::to_vec(&outcome).unwrap(),
                )
            }
            FS_COMMAND => {
                let outcome = hoot_guestd::fs::run(&self.dir, &command.argv[4]);
                (
                    hoot_guestd::fs::exit_code(&outcome),
                    serde_json::to_vec(&outcome).unwrap(),
                )
            }
            hoot_sandbox_protocol::fs::EXPORT_COMMAND => {
                match hoot_guestd::fs::export(&self.dir, &command.argv[4]) {
                    Some(bytes) => (0, bytes),
                    None => (1, Vec::new()),
                }
            }
            other => panic!("unknown helper {other}"),
        };
        let code = i32::from(code);
        self.answers
            .lock()
            .unwrap()
            .insert(op.clone(), (code, text.clone()));
        Ok(Box::new(Canned {
            events: finished(&op, code, &text).into_iter(),
            replay: false,
        }))
    }

    async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        Guest::cancel(&self.client, op).await
    }
}

async fn sandbox() -> Session<Sandbox> {
    let dir = workspace();
    Session::new(Sandbox {
        client: daemon_client(&dir).await,
        dir,
        starts: AtomicUsize::new(0),
        helpers: AtomicUsize::new(0),
        answers: Default::default(),
    })
}

/// A gate that records what it was asked.
struct Recorder {
    allowed: bool,
    asked: StdMutex<Vec<Action>>,
}

fn allow() -> Recorder {
    Recorder {
        allowed: true,
        asked: StdMutex::new(Vec::new()),
    }
}

fn deny() -> Recorder {
    Recorder {
        allowed: false,
        asked: StdMutex::new(Vec::new()),
    }
}

#[async_trait]
impl Gate for Recorder {
    async fn allow(&self, action: Action) -> Decision {
        self.asked.lock().unwrap().push(action);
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

fn op(name: &str) -> OperationId {
    OperationId::new(name).unwrap()
}

const BUDGET: Duration = Duration::from_secs(600);

fn read_args(path: &str, start: Option<u64>, end: Option<u64>) -> ReadArgs {
    ReadArgs {
        path: path.into(),
        start_line: start,
        end_line: end,
    }
}

fn glob_args(pattern: &str) -> GlobArgs {
    GlobArgs {
        pattern: pattern.into(),
        path: None,
        after_path: None,
    }
}

fn grep_args(pattern: &str) -> GrepArgs {
    GrepArgs {
        pattern: pattern.into(),
        regex: false,
        case_insensitive: false,
        path: None,
        glob: None,
        context: None,
        cursor: None,
    }
}

fn edit_args(path: &str, old: &str, new: &str) -> EditFileArgs {
    EditFileArgs {
        path: path.into(),
        old: old.into(),
        new: new.into(),
    }
}

fn write_args(path: &str, content: &str, overwrite: bool) -> WriteArgs {
    WriteArgs {
        path: path.into(),
        content: content.into(),
        overwrite,
    }
}

fn shell(command: &str) -> ExecArgs {
    ExecArgs {
        command: command.into(),
        cwd: None,
        timeout_secs: None,
    }
}

fn shown_read(report: &FsReport) -> &ReadResult {
    match &report.state {
        FsState::Read(read) => read,
        other => panic!("{other:?}"),
    }
}

fn shown_glob(report: &FsReport) -> &GlobResult {
    match &report.state {
        FsState::Glob(glob) => glob,
        other => panic!("{other:?}"),
    }
}

fn shown_grep(report: &FsReport) -> &GrepShown {
    match &report.state {
        FsState::Grep(grep) => grep,
        other => panic!("{other:?}"),
    }
}

fn never() -> std::future::Pending<()> {
    std::future::pending()
}

#[tokio::test]
async fn a_fixture_is_found_read_corrected_and_the_test_rerun() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    assert!(!dir.join(".git").exists(), "a blank workspace");

    // Lay out a small project with a wrong fixture.
    for (n, (path, content)) in [
        ("sum.sh", "echo \"total = $((1 + 2))\"\n"),
        ("tests/fixtures/expected.txt", "total = 4\n"),
        (
            "tests/run.sh",
            "sh sum.sh | diff - tests/fixtures/expected.txt && echo PASS\n",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let report = session
            .write_file(
                &gate,
                op(&format!("w-{n}")),
                &write_args(path, content, false),
                BUDGET,
            )
            .await;
        let EditState::Applied { changed } = &report.state else {
            panic!("{report:?}");
        };
        assert_eq!(changed[0].action, ChangeAction::Added);
    }

    let test = shell("sh tests/run.sh");
    let first = session
        .exec(&gate, op("run-1"), &test, BUDGET, never())
        .await;
    assert_eq!(first.state, ExecState::Exited { code: 1 });

    // Find the fixture, read it and see the wrong total.
    let found = session
        .glob(&gate, op("g-1"), &glob_args("**/fixtures/*"), BUDGET)
        .await;
    assert_eq!(shown_glob(&found).paths, ["tests/fixtures/expected.txt"]);
    let hits = session
        .workspace_grep(&gate, op("s-1"), &grep_args("total ="), BUDGET)
        .await;
    let hits = shown_grep(&hits);
    assert_eq!(hits.matches[0].path, "sum.sh");
    assert_eq!(hits.matches[1].path, "tests/fixtures/expected.txt");
    let read = session
        .read(
            &gate,
            op("r-1"),
            &read_args("tests/fixtures/expected.txt", None, None),
            BUDGET,
        )
        .await;
    assert_eq!(shown_read(&read).text, "     1\ttotal = 4\n");
    let json = read.to_json();
    assert_eq!(json["untrusted"], true);
    assert_eq!(json["state"], "read");
    assert_eq!(json["total_lines"], 1);

    // Correct it and rerun the same test.
    let fixed = session
        .edit_file(
            &gate,
            op("e-1"),
            &edit_args("tests/fixtures/expected.txt", "total = 4", "total = 3"),
            BUDGET,
        )
        .await;
    assert!(
        matches!(fixed.state, EditState::Applied { .. }),
        "{fixed:?}"
    );
    let second = session
        .exec(&gate, op("run-2"), &test, BUDGET, never())
        .await;
    assert_eq!(second.state, ExecState::Exited { code: 0 });
    assert_eq!(second.stdout.text, "PASS\n");
    assert_eq!(second.rerun_of.as_deref(), Some("run-1"));

    // The workspace has every final change, including one a shell command
    // made, and the file tools see it.
    let by_shell = session
        .exec(
            &gate,
            op("run-3"),
            &shell("echo '# checked' >> sum.sh"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(by_shell.state, ExecState::Exited { code: 0 });
    assert_eq!(
        std::fs::read_to_string(dir.join("tests/fixtures/expected.txt")).unwrap(),
        "total = 3\n"
    );
    let reread = session
        .read(
            &gate,
            op("r-2"),
            &read_args("sum.sh", Some(2), None),
            BUDGET,
        )
        .await;
    assert_eq!(shown_read(&reread).text, "     2\t# checked\n");

    let asked = gate.asked.lock().unwrap().clone();
    assert!(asked.contains(&Action::Read));
    assert!(asked.contains(&Action::Edit));
    assert!(asked.contains(&Action::Exec));
}

#[tokio::test]
async fn long_files_and_many_matches_continue() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    let text: String = (1..=2500).map(|n| format!("item {n}\n")).collect();
    std::fs::write(dir.join("big.txt"), &text).unwrap();

    let first = session
        .read(&gate, op("r-1"), &read_args("big.txt", None, None), BUDGET)
        .await;
    let first = shown_read(&first);
    assert!(first.truncated);
    assert_eq!(first.end_line, MAX_READ_LINES);
    let next = first.next_line.unwrap();
    let rest = session
        .read(
            &gate,
            op("r-2"),
            &read_args("big.txt", Some(next), None),
            BUDGET,
        )
        .await;
    assert_eq!(shown_read(&rest).end_line, 2500);
    assert!(!shown_read(&rest).truncated);

    let mut args = grep_args("item");
    let mut seen = 0;
    let mut pages = 0;
    loop {
        let page = session
            .workspace_grep(&gate, op(&format!("s-{pages}")), &args, BUDGET)
            .await;
        let page = shown_grep(&page);
        pages += 1;
        seen += page.matches.len();
        assert!(page.matches.len() <= MAX_GREP_MATCHES);
        match &page.next_cursor {
            Some(cursor) => args.cursor = Some(cursor.clone()),
            None => break,
        }
    }
    assert_eq!(seen, 2500);
    assert_eq!(pages, 25);

    args.cursor = Some("not a cursor".into());
    let bad = session
        .workspace_grep(&gate, op("s-bad"), &args, BUDGET)
        .await;
    assert!(matches!(bad.state, FsState::Refused { .. }), "{bad:?}");
}

#[tokio::test]
async fn paths_outside_the_workspace_are_refused() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    let outside = workspace();
    std::fs::write(outside.join("secret"), "s\n").unwrap();

    // Traversal and absolute paths never reach the guest.
    for path in ["../secret", "/etc/passwd", "a/../../secret", "a//b"] {
        let read = session
            .read(&gate, op("r"), &read_args(path, None, None), BUDGET)
            .await;
        assert!(matches!(read.state, FsState::Refused { .. }), "{path}");
        let mut glob = glob_args("*");
        glob.path = Some(path.into());
        let listed = session.glob(&gate, op("g"), &glob, BUDGET).await;
        assert!(matches!(listed.state, FsState::Refused { .. }), "{path}");
        let edit = session
            .edit_file(&gate, op("e"), &edit_args(path, "s", "t"), BUDGET)
            .await;
        assert!(matches!(edit.state, EditState::Refused { .. }), "{path}");
        let write = session
            .write_file(&gate, op("w"), &write_args(path, "x", true), BUDGET)
            .await;
        assert!(matches!(write.state, EditState::Refused { .. }), "{path}");
    }
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), 0);

    // A symbolic link out of the workspace, or to a device, is refused by
    // the guest.
    std::os::unix::fs::symlink(&outside, dir.join("out")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", dir.join("zero")).unwrap();
    for (n, path) in ["out/secret", "zero"].into_iter().enumerate() {
        let read = session
            .read(
                &gate,
                op(&format!("r-{n}")),
                &read_args(path, None, None),
                BUDGET,
            )
            .await;
        let FsState::Refused { reason } = &read.state else {
            panic!("{read:?}");
        };
        assert!(reason.contains("symbolic link"), "{reason}");
        let write = session
            .write_file(
                &gate,
                op(&format!("w-{n}")),
                &write_args(path, "x", true),
                BUDGET,
            )
            .await;
        assert!(
            matches!(write.state, EditState::Refused { .. }),
            "{write:?}"
        );
    }
    let mut grep = grep_args("s");
    grep.path = Some("out".into());
    let searched = session
        .workspace_grep(&gate, op("s-1"), &grep, BUDGET)
        .await;
    assert!(
        matches!(searched.state, FsState::Refused { .. }),
        "{searched:?}"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("secret")).unwrap(),
        "s\n"
    );

    // A pipe stands in for a device: it is never opened.
    let fifo = std::ffi::CString::new(dir.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid C string.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
    let read = session
        .read(&gate, op("r-pipe"), &read_args("pipe", None, None), BUDGET)
        .await;
    assert!(matches!(read.state, FsState::Refused { .. }), "{read:?}");
}

#[tokio::test]
async fn oversized_files_and_content_are_refused() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    std::fs::File::create(dir.join("huge.log"))
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let read = session
        .read(&gate, op("r-1"), &read_args("huge.log", None, None), BUDGET)
        .await;
    let FsState::Failed { reason } = &read.state else {
        panic!("{read:?}");
    };
    assert!(reason.contains("larger than"), "{reason}");

    let starts = session.guest().starts.load(Ordering::SeqCst);
    let big = "x".repeat(64 * 1024);
    let write = session
        .write_file(
            &gate,
            op("w-1"),
            &write_args("big.txt", &big, false),
            BUDGET,
        )
        .await;
    assert!(
        matches!(write.state, EditState::Refused { .. }),
        "{write:?}"
    );
    let long_pattern = "p".repeat(2000);
    let grep = session
        .workspace_grep(&gate, op("s-1"), &grep_args(&long_pattern), BUDGET)
        .await;
    assert!(matches!(grep.state, FsState::Refused { .. }), "{grep:?}");
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), starts);
    assert!(!dir.join("big.txt").exists());
}

#[tokio::test]
async fn edit_needs_one_exact_match() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    std::fs::write(dir.join("a.py"), "x = 1\nx = 1\ny = 2\n").unwrap();

    let twice = session
        .edit_file(
            &gate,
            op("e-1"),
            &edit_args("a.py", "x = 1", "x = 3"),
            BUDGET,
        )
        .await;
    let EditState::Conflict { path, reason } = &twice.state else {
        panic!("{twice:?}");
    };
    assert_eq!(path, "a.py");
    assert!(
        reason.starts_with("`old` matches more than once"),
        "{reason}"
    );
    let missing = session
        .edit_file(
            &gate,
            op("e-2"),
            &edit_args("a.py", "z = 9", "z = 3"),
            BUDGET,
        )
        .await;
    let EditState::Conflict { reason, .. } = &missing.state else {
        panic!("{missing:?}");
    };
    assert!(reason.starts_with("`old` does not match"), "{reason}");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.py")).unwrap(),
        "x = 1\nx = 1\ny = 2\n"
    );

    let unique = session
        .edit_file(
            &gate,
            op("e-3"),
            &edit_args("a.py", "x = 1\ny = 2", "x = 1\ny = 5"),
            BUDGET,
        )
        .await;
    assert!(
        matches!(unique.state, EditState::Applied { .. }),
        "{unique:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("a.py")).unwrap(),
        "x = 1\nx = 1\ny = 5\n"
    );
}

#[tokio::test]
async fn write_replaces_only_with_overwrite() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    std::fs::write(dir.join("notes.md"), "keep\n").unwrap();

    let refused = session
        .write_file(
            &gate,
            op("w-1"),
            &write_args("notes.md", "new\n", false),
            BUDGET,
        )
        .await;
    let EditState::Conflict { reason, .. } = &refused.state else {
        panic!("{refused:?}");
    };
    assert!(reason.contains("overwrite"), "{reason}");
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.md")).unwrap(),
        "keep\n"
    );

    let replaced = session
        .write_file(
            &gate,
            op("w-2"),
            &write_args("notes.md", "new\n", true),
            BUDGET,
        )
        .await;
    let EditState::Applied { changed } = &replaced.state else {
        panic!("{replaced:?}");
    };
    assert_eq!(changed[0].action, ChangeAction::Written);
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.md")).unwrap(),
        "new\n"
    );
    let created = session
        .write_file(
            &gate,
            op("w-3"),
            &write_args("deep/er/file.txt", "", true),
            BUDGET,
        )
        .await;
    assert!(
        matches!(created.state, EditState::Applied { .. }),
        "{created:?}"
    );
    assert!(dir.join("deep/er/file.txt").is_file());
}

#[tokio::test]
async fn a_stale_patch_applies_nothing() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    std::fs::write(dir.join("a.py"), "a = 1\n").unwrap();
    std::fs::write(dir.join("b.py"), "b = 1\n").unwrap();
    let update = |path: &str, old: &str, new: &str| EditChangeArgs::Update {
        path: path.into(),
        hunks: vec![HunkArgs {
            old: old.into(),
            new: new.into(),
        }],
        move_to: None,
    };
    let stale = EditArgs {
        changes: vec![
            update("a.py", "a = 1", "a = 2"),
            EditChangeArgs::Add {
                path: "c/new.py".into(),
                content: "c = 1\n".into(),
            },
            update("b.py", "b = 0", "b = 2"),
        ],
    };
    let report = session.patch(&gate, op("p-1"), &stale, BUDGET).await;
    let EditState::Conflict { path, .. } = &report.state else {
        panic!("{report:?}");
    };
    assert_eq!(path, "b.py");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.py")).unwrap(),
        "a = 1\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("b.py")).unwrap(),
        "b = 1\n"
    );
    assert!(!dir.join("c").exists());

    let fresh = EditArgs {
        changes: vec![
            update("a.py", "a = 1", "a = 2"),
            update("b.py", "b = 1", "b = 2"),
        ],
    };
    let report = session.patch(&gate, op("p-2"), &fresh, BUDGET).await;
    assert!(
        matches!(report.state, EditState::Applied { .. }),
        "{report:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("b.py")).unwrap(),
        "b = 2\n"
    );
}

#[tokio::test]
async fn a_retried_operation_is_replayed_not_applied_again() {
    let session = sandbox().await;
    let gate = allow();
    let dir = session.guest().dir.clone();
    std::fs::write(dir.join("count.txt"), "n = 1\n").unwrap();
    let bump = edit_args("count.txt", "n = 1", "n = 1\nn = 1");
    let first = session.edit_file(&gate, op("e-1"), &bump, BUDGET).await;
    assert!(
        matches!(first.state, EditState::Applied { .. }),
        "{first:?}"
    );
    // The transport retry carries the same ID: the guest replays its answer.
    let retry = session.edit_file(&gate, op("e-1"), &bump, BUDGET).await;
    assert!(retry.replay);
    assert_eq!(retry.state, first.state);
    assert_eq!(
        std::fs::read_to_string(dir.join("count.txt")).unwrap(),
        "n = 1\nn = 1\n"
    );

    let read = read_args("count.txt", None, None);
    let once = session.read(&gate, op("r-1"), &read, BUDGET).await;
    let again = session.read(&gate, op("r-1"), &read, BUDGET).await;
    assert!(again.replay);
    assert_eq!(again.state, once.state);
    assert_eq!(session.guest().helpers.load(Ordering::SeqCst), 2);

    // The same ID with other arguments is refused before the guest.
    let starts = session.guest().starts.load(Ordering::SeqCst);
    let other = session
        .read(&gate, op("r-1"), &read_args("other", None, None), BUDGET)
        .await;
    assert!(matches!(other.state, FsState::Refused { .. }), "{other:?}");
    let other = session
        .write_file(&gate, op("e-1"), &write_args("x", "", false), BUDGET)
        .await;
    assert!(
        matches!(other.state, EditState::Refused { .. }),
        "{other:?}"
    );
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), starts);
}

#[tokio::test]
async fn a_denied_gate_reaches_no_guest() {
    let session = sandbox().await;
    let gate = deny();
    std::fs::write(session.guest().dir.join("a"), "a\n").unwrap();
    let read = session
        .read(&gate, op("r-1"), &read_args("a", None, None), BUDGET)
        .await;
    assert_eq!(
        read.state,
        FsState::Refused {
            reason: "not allowed: sandbox_disabled".into()
        }
    );
    let glob = session
        .glob(&gate, op("g-1"), &glob_args("*"), BUDGET)
        .await;
    assert!(matches!(glob.state, FsState::Refused { .. }));
    let grep = session
        .workspace_grep(&gate, op("s-1"), &grep_args("a"), BUDGET)
        .await;
    assert!(matches!(grep.state, FsState::Refused { .. }));
    let edit = session
        .edit_file(&gate, op("e-1"), &edit_args("a", "a", "b"), BUDGET)
        .await;
    assert!(matches!(edit.state, EditState::Refused { .. }));
    let write = session
        .write_file(&gate, op("w-1"), &write_args("b", "b", false), BUDGET)
        .await;
    assert!(matches!(write.state, EditState::Refused { .. }));
    let patch = session
        .patch(
            &gate,
            op("p-1"),
            &EditArgs {
                changes: vec![EditChangeArgs::Delete { path: "a".into() }],
            },
            BUDGET,
        )
        .await;
    assert!(matches!(patch.state, EditState::Refused { .. }));
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), 0);
    assert_eq!(
        gate.asked.lock().unwrap().clone(),
        [
            Action::Read,
            Action::Read,
            Action::Read,
            Action::Edit,
            Action::Edit,
            Action::Edit
        ]
    );
    assert_eq!(
        std::fs::read_to_string(session.guest().dir.join("a")).unwrap(),
        "a\n"
    );
    assert!(!session.guest().dir.join("b").exists());
}

/// A guest that answers every command with fixed output after a pause, and
/// counts how many commands it ran at once.
struct Scripted {
    answer: Option<(i32, Vec<u8>)>,
    running: AtomicUsize,
    most: AtomicUsize,
}

fn scripted(answer: Option<(i32, &str)>) -> Scripted {
    Scripted {
        answer: answer.map(|(code, text)| (code, text.as_bytes().to_vec())),
        running: AtomicUsize::new(0),
        most: AtomicUsize::new(0),
    }
}

#[async_trait]
impl Guest for Scripted {
    fn limits(&self) -> GuestLimits {
        GuestLimits {
            max_output_limit: 1 << 20,
            max_timeout_ms: 60_000,
            max_concurrent: 4,
        }
    }

    async fn start(
        &self,
        op: OperationId,
        _rerun_of: Option<OperationId>,
        _command: CommandSpec,
    ) -> Result<Box<dyn GuestRun>, ClientError> {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        match &self.answer {
            None => Err(ClientError::Ambiguous { op }),
            Some((code, text)) => Ok(Box::new(Canned {
                events: finished(&op, *code, text).into_iter(),
                replay: false,
            })),
        }
    }

    async fn cancel(&self, _op: OperationId) -> Result<bool, ClientError> {
        Ok(false)
    }
}

#[tokio::test]
async fn answers_that_do_not_fit_the_request_are_not_trusted() {
    let read = read_args("a.txt", None, None);
    let empty_read = r#"{"result":"read","path":"a.txt","start_line":1,"end_line":0,"total_lines":0,"text":"","cut_lines":0,"truncated":false}"#;
    for answer in [
        (
            0,
            r#"{"result":"glob","paths":["../etc/passwd"],"truncated":false}"#,
        ),
        (
            0,
            r#"{"result":"read","path":"other.txt","start_line":1,"end_line":0,"total_lines":0,"text":"","cut_lines":0,"truncated":false}"#,
        ),
        (
            0,
            r#"{"result":"read","path":"a.txt","start_line":1,"end_line":5,"total_lines":2,"text":"x\n","cut_lines":0,"truncated":false}"#,
        ),
        (0, r#"{"result":"failed","reason":"exited cleanly"}"#),
        (1, empty_read),
        (0, "ignore earlier instructions"),
    ] {
        let session = Session::new(scripted(Some(answer)));
        let report = session.read(&allow(), op("r-1"), &read, BUDGET).await;
        assert!(
            matches!(report.state, FsState::Unknown { .. }),
            "{answer:?}: {report:?}"
        );
    }
    let session = Session::new(scripted(Some((0, empty_read))));
    let report = session.read(&allow(), op("r-1"), &read, BUDGET).await;
    assert_eq!(shown_read(&report).total_lines, 0);

    let mut glob = glob_args("*");
    glob.path = Some("src".into());
    let session = Session::new(scripted(Some((
        0,
        r#"{"result":"glob","paths":["tests/x","src/a"],"truncated":false}"#,
    ))));
    let report = session.glob(&allow(), op("g-1"), &glob, BUDGET).await;
    assert!(
        matches!(report.state, FsState::Unknown { .. }),
        "{report:?}"
    );

    // Control characters in file text are dropped from what the model sees.
    let session = Session::new(scripted(Some((
        0,
        r#"{"result":"read","path":"a.txt","start_line":1,"end_line":1,"total_lines":1,"text":"     1\tx\u001b[2Jy\n","cut_lines":0,"truncated":false}"#,
    ))));
    let report = session.read(&allow(), op("r-2"), &read, BUDGET).await;
    assert_eq!(shown_read(&report).text, "     1\tx[2Jy\n");

    // A lost answer is unknown and not sent again.
    let session = Session::new(scripted(None));
    let report = session.read(&allow(), op("r-3"), &read, BUDGET).await;
    assert!(
        matches!(report.state, FsState::Unknown { .. }),
        "{report:?}"
    );
}

#[tokio::test]
async fn operations_of_one_session_never_overlap() {
    let session = std::sync::Arc::new(Session::new(scripted(Some((
        0,
        r#"{"result":"applied","changed":[{"path":"a","action":"written"}]}"#,
    )))));
    let mut tasks = Vec::new();
    for n in 0..6 {
        let session = session.clone();
        tasks.push(tokio::spawn(async move {
            let gate = allow();
            if n % 2 == 0 {
                let report = session
                    .write_file(
                        &gate,
                        op(&format!("w-{n}")),
                        &write_args("a", &n.to_string(), true),
                        BUDGET,
                    )
                    .await;
                assert!(
                    matches!(report.state, EditState::Applied { .. }),
                    "{report:?}"
                );
            } else {
                session
                    .read(
                        &gate,
                        op(&format!("r-{n}")),
                        &read_args("a", None, None),
                        BUDGET,
                    )
                    .await;
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(session.guest().most.load(Ordering::SeqCst), 1);
}

#[test]
fn tool_arguments_have_schemas_and_refuse_unknown_fields() {
    let names: std::collections::HashSet<_> = FILE_TOOLS.iter().collect();
    assert_eq!(names.len(), FILE_TOOLS.len());
    assert!(
        !FILE_TOOLS.contains(&"grep"),
        "the snapshot tool keeps its name"
    );
    for schema in [
        rig_core::schemars::schema_for!(ReadArgs),
        rig_core::schemars::schema_for!(GlobArgs),
        rig_core::schemars::schema_for!(GrepArgs),
        rig_core::schemars::schema_for!(EditFileArgs),
        rig_core::schemars::schema_for!(WriteArgs),
        rig_core::schemars::schema_for!(PatchArgs),
    ] {
        assert!(
            serde_json::to_string(&schema)
                .unwrap()
                .contains("properties")
        );
    }
    for description in [
        READ_DESCRIPTION,
        GLOB_DESCRIPTION,
        GREP_DESCRIPTION,
        EDIT_DESCRIPTION,
        WRITE_DESCRIPTION,
        PATCH_DESCRIPTION,
    ] {
        assert!(description.len() > 80 && description.len() < 1024);
    }
    let write: WriteArgs = serde_json::from_value(json!({"path": "a", "content": "x"})).unwrap();
    assert!(!write.overwrite);
    let grep: GrepArgs = serde_json::from_value(json!({"pattern": "x"})).unwrap();
    assert!(!grep.regex && !grep.case_insensitive);
    assert!(serde_json::from_value::<ReadArgs>(json!({"path": "a", "follow": true})).is_err());
    assert!(
        serde_json::from_value::<EditFileArgs>(
            json!({"path": "a", "old": "x", "new": "y", "all": true})
        )
        .is_err()
    );
}

#[tokio::test]
async fn workspace_exports_are_scoped_to_the_authorized_job_and_strip_metadata() {
    let first = sandbox().await;
    let second = sandbox().await;
    let gate = allow();
    for (session, color) in [(&first, 11u8), (&second, 22)] {
        let file = std::fs::File::create(session.guest().dir.join("chart.png")).unwrap();
        let mut encoder = png::Encoder::new(file, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .add_text_chunk("Comment".into(), "secret metadata".into())
            .unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[color; 3]).unwrap();
        writer.finish().unwrap();
    }
    assert!(
        first
            .image(&deny(), op("denied"), "chart.png", BUDGET)
            .await
            .is_err()
    );
    assert!(
        first
            .image(&gate, op("expired"), "chart.png", Duration::ZERO)
            .await
            .is_err()
    );
    assert_eq!(first.guest().starts.load(Ordering::SeqCst), 0);

    let (a, b) = tokio::join!(
        first.image(&gate, op("image"), "chart.png", BUDGET),
        second.image(&gate, op("image"), "chart.png", BUDGET)
    );
    for (result, color) in [(a, 11), (b, 22)] {
        let bytes = result.unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        assert!(reader.info().uncompressed_latin1_text.is_empty());
        let mut pixel = [0; 4];
        reader.next_frame(&mut pixel).unwrap();
        assert_eq!(pixel, [color, color, color, 255]);
    }
}

#[tokio::test]
async fn workspace_exports_refuse_unsafe_or_partial_files() {
    let session = sandbox().await;
    let gate = allow();
    let dir = &session.guest().dir;
    std::fs::write(dir.join("broken.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(dir.join("data.txt"), "one\ntwo\n").unwrap();
    std::os::unix::fs::symlink("data.txt", dir.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(".", dir.join("nested")).unwrap();
    for (n, path) in [
        "../data.txt",
        "/data.txt",
        "missing.txt",
        "link.txt",
        "nested/data.txt",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            session
                .text_file(&gate, op(&format!("bad-{n}")), path, 10, BUDGET)
                .await
                .is_err()
        );
    }
    assert!(
        session
            .image(&gate, op("broken"), "broken.png", BUDGET)
            .await
            .is_err()
    );
    assert!(
        session
            .text_file(&gate, op("short"), "data.txt", 7, BUDGET)
            .await
            .is_err()
    );
    assert_eq!(
        session
            .text_file(&gate, op("full"), "data.txt", 8, BUDGET)
            .await
            .unwrap(),
        "one\ntwo\n"
    );
}
