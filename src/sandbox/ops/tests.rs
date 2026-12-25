//! The operations against the real guest daemon, served in process over an
//! in-memory stream that stands in for the virtio-serial port. Edits run the
//! daemon's real edit code in process, since the guest image's helper binary
//! is not on the host.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use hoot_guestd::{Daemon, DaemonConfig};
use hoot_sandbox_protocol::client::{ClientConfig, ClientError, ExecEvent, GuestClient};
use hoot_sandbox_protocol::edit::{ChangeAction, EditChange, EditPatch, Hunk};
use hoot_sandbox_protocol::{
    CommandSpec, Finished, GuestLimits, JobId, OperationId, Outcome, StreamKind, StreamSummary,
};

use super::*;

fn workspace() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hoot-sandbox-ops-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A real daemon and a client connected to it.
async fn guest(dir: &Path) -> GuestClient {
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

/// The real daemon for commands, and the daemon's edit code in process for
/// the edit helper. Counts what reached the guest.
struct Sandbox {
    client: GuestClient,
    dir: PathBuf,
    starts: AtomicUsize,
    reruns: AtomicUsize,
    edits: AtomicUsize,
    /// Edit answers by operation ID, replayed like the daemon replays.
    answers: std::sync::Mutex<std::collections::HashMap<OperationId, (i32, Vec<u8>)>>,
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
    vec![
        ExecEvent::Output {
            stream: StreamKind::Stdout,
            data: stdout.to_vec(),
        },
        ExecEvent::Finished(Finished {
            op: op.clone(),
            outcome: Outcome::Exited { code },
            elapsed_ms: 1,
            stdout: summary(stdout.len()),
            stderr: summary(0),
        }),
    ]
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
        if rerun_of.is_some() {
            self.reruns.fetch_add(1, Ordering::SeqCst);
        }
        if command.argv[0] == EDIT_HELPER {
            self.edits.fetch_add(1, Ordering::SeqCst);
            assert_eq!(command.argv[1..4], ["edit", "--workspace", GUEST_WORKSPACE]);
            if let Some((code, text)) = self.answers.lock().unwrap().get(&op).cloned() {
                return Ok(Box::new(Canned {
                    events: finished(&op, code, &text).into_iter(),
                    replay: true,
                }));
            }
            let outcome = hoot_guestd::edit::run(&self.dir, &command.argv[4]);
            let code = hoot_guestd::edit::exit_code(&outcome) as i32;
            let text = serde_json::to_vec(&outcome).unwrap();
            self.answers
                .lock()
                .unwrap()
                .insert(op.clone(), (code, text.clone()));
            return Ok(Box::new(Canned {
                events: finished(&op, code, &text).into_iter(),
                replay: false,
            }));
        }
        Guest::start(&self.client, op, rerun_of, command).await
    }

    async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        Guest::cancel(&self.client, op).await
    }
}

async fn sandbox() -> Session<Sandbox> {
    let dir = workspace();
    Session::new(Sandbox {
        client: guest(&dir).await,
        dir,
        starts: AtomicUsize::new(0),
        reruns: AtomicUsize::new(0),
        edits: AtomicUsize::new(0),
        answers: Default::default(),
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

fn op(name: &str) -> OperationId {
    OperationId::new(name).unwrap()
}

fn cmd(command: &str) -> ExecArgs {
    ExecArgs {
        command: command.into(),
        cwd: None,
        timeout_secs: None,
    }
}

const BUDGET: Duration = Duration::from_secs(600);

fn never() -> std::future::Pending<()> {
    std::future::pending()
}

#[tokio::test]
async fn a_command_succeeds() {
    let session = sandbox().await;
    let gate = allow();
    let report = session
        .exec(
            &gate,
            op("op-1"),
            &cmd("echo hello; echo oops >&2"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.state, ExecState::Exited { code: 0 });
    assert_eq!(report.stdout.text, "hello\n");
    assert_eq!(report.stderr.text, "oops\n");
    assert_eq!(report.timeout_ms, MAX_COMMAND_SECS.min(30) * 1000);
    assert!(!report.replay);
    let json = report.to_json();
    assert_eq!(json["untrusted"], true);
    assert_eq!(json["state"], "exited");
    assert_eq!(json["code"], 0);
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_non_zero_exit_is_reported() {
    let session = sandbox().await;
    let report = session
        .exec(
            &allow(),
            op("op-1"),
            &cmd("echo failing >&2; exit 3"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.state, ExecState::Exited { code: 3 });
    assert_eq!(report.stderr.text, "failing\n");
}

#[tokio::test]
async fn a_command_times_out_within_the_budget() {
    let session = sandbox().await;
    let mut args = cmd("echo started; sleep 30");
    args.timeout_secs = Some(60);
    // The budget is shorter than the request, so it wins.
    let report = session
        .exec(
            &allow(),
            op("op-1"),
            &args,
            Duration::from_millis(1500),
            never(),
        )
        .await;
    assert_eq!(report.state, ExecState::TimedOut);
    assert_eq!(report.timeout_ms, 1500);
    assert_eq!(report.stdout.text, "started\n");
    assert!(report.elapsed_ms < 10_000);
}

#[tokio::test]
async fn cancelling_stops_the_command_and_its_children() {
    let session = sandbox().await;
    let dir = session.guest().dir.clone();
    let cancel = tokio::time::sleep(Duration::from_millis(500));
    let report = session
        .exec(
            &allow(),
            op("op-1"),
            &cmd("(sleep 3; touch child-ran) & echo waiting; sleep 30"),
            BUDGET,
            cancel,
        )
        .await;
    assert_eq!(report.state, ExecState::Cancelled);
    assert_eq!(report.stdout.text, "waiting\n");
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!dir.join("child-ran").exists(), "a descendant survived");
}

#[tokio::test]
async fn long_output_keeps_its_start_and_end() {
    let session = sandbox().await;
    let report = session
        .exec(
            &allow(),
            op("op-1"),
            &cmd("echo FIRST; head -c 100000 /dev/zero | tr '\\0' x; echo; echo LAST"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.state, ExecState::Exited { code: 0 });
    let text = &report.stdout.text;
    assert!(text.starts_with("FIRST\n"), "{}", &text[..20]);
    assert!(text.ends_with("LAST\n"));
    assert!(text.contains("bytes omitted"));
    assert!(text.len() < SHOWN_HEAD + SHOWN_TAIL + 100);
    assert_eq!(report.stdout.bytes, 100_012);
    assert!(report.stdout.omitted > 0);
    assert!(!report.stdout.guest_truncated);
}

#[tokio::test]
async fn control_characters_are_dropped_from_output() {
    let session = sandbox().await;
    let report = session
        .exec(
            &allow(),
            op("op-1"),
            &cmd("printf 'a\\033[2Jb\\rc\\tz\\n'"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(report.stdout.text, "a[2Jbc\tz\n");
}

#[tokio::test]
async fn the_working_directory_stays_in_the_workspace() {
    let session = sandbox().await;
    std::fs::create_dir(session.guest().dir.join("sub")).unwrap();
    let mut args = cmd("pwd");
    args.cwd = Some("sub".into());
    let report = session
        .exec(&allow(), op("op-1"), &args, BUDGET, never())
        .await;
    assert_eq!(report.state, ExecState::Exited { code: 0 });
    assert!(report.stdout.text.trim_end().ends_with("/sub"));
    for bad in ["/etc", "../x", "a/../.."] {
        args.cwd = Some(bad.into());
        let report = session
            .exec(&allow(), op("op-2"), &args, BUDGET, never())
            .await;
        assert!(matches!(report.state, ExecState::Refused { .. }), "{bad}");
    }
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_denied_gate_reaches_no_guest() {
    let session = sandbox().await;
    let gate = Allow {
        allowed: false,
        asked: AtomicUsize::new(0),
    };
    let report = session
        .exec(&gate, op("op-1"), &cmd("touch x"), BUDGET, never())
        .await;
    assert_eq!(
        report.state,
        ExecState::Refused {
            reason: "not allowed: sandbox_disabled".into()
        }
    );
    let patch = EditPatch {
        changes: vec![EditChange::Add {
            path: "x".into(),
            content: String::new(),
        }],
    };
    let edit = session.edit(&gate, op("op-2"), &patch, BUDGET).await;
    assert!(matches!(edit.state, EditState::Refused { .. }));
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), 0);
    assert!(!session.guest().dir.join("x").exists());
}

#[tokio::test]
async fn no_budget_means_no_command() {
    let session = sandbox().await;
    let report = session
        .exec(
            &allow(),
            op("op-1"),
            &cmd("true"),
            Duration::from_millis(200),
            never(),
        )
        .await;
    assert!(matches!(report.state, ExecState::Refused { .. }));
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_edit_outside_the_workspace_is_refused() {
    let session = sandbox().await;
    let outside = workspace();
    std::fs::write(outside.join("secret"), "s\n").unwrap();
    for path in ["../secret", "/etc/passwd", "a/../../secret"] {
        let patch = EditPatch {
            changes: vec![EditChange::Add {
                path: path.into(),
                content: "x".into(),
            }],
        };
        let report = session.edit(&allow(), op("op-1"), &patch, BUDGET).await;
        assert!(matches!(report.state, EditState::Refused { .. }), "{path}");
    }
    // None of them reached the guest.
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), 0);

    // A symbolic link out of the workspace is refused by the guest helper.
    std::os::unix::fs::symlink(&outside, session.guest().dir.join("out")).unwrap();
    let patch = EditPatch {
        changes: vec![EditChange::Update {
            path: "out/secret".into(),
            hunks: vec![Hunk {
                old: "s".into(),
                new: "t".into(),
            }],
            move_to: None,
        }],
    };
    let report = session.edit(&allow(), op("op-2"), &patch, BUDGET).await;
    let EditState::Refused { reason } = &report.state else {
        panic!("{report:?}");
    };
    assert!(reason.contains("symbolic link"), "{reason}");
    assert_eq!(
        std::fs::read_to_string(outside.join("secret")).unwrap(),
        "s\n"
    );
}

#[tokio::test]
async fn a_failing_test_is_fixed_and_rerun() {
    let session = sandbox().await;
    let gate = allow();
    // Build a small fixture in the empty workspace.
    let create = EditPatch {
        changes: vec![
            EditChange::Add {
                path: "calc.sh".into(),
                content: "add() { echo $(($1 - $2)); }\n".into(),
            },
            EditChange::Add {
                path: "tests/test_calc.sh".into(),
                content:
                    ". ./calc.sh\n[ \"$(add 2 3)\" = 5 ] && echo PASS || { echo FAIL; exit 1; }\n"
                        .into(),
            },
        ],
    };
    let created = session.edit(&gate, op("edit-1"), &create, BUDGET).await;
    let EditState::Applied { changed } = &created.state else {
        panic!("{created:?}");
    };
    assert_eq!(changed[1].path, "tests/test_calc.sh");
    assert_eq!(changed[1].action, ChangeAction::Added);
    assert!(!session.guest().dir.join(".git").exists());

    let test = cmd("sh tests/test_calc.sh");
    let first = session
        .exec(&gate, op("run-1"), &test, BUDGET, never())
        .await;
    assert_eq!(first.state, ExecState::Exited { code: 1 });
    assert_eq!(first.stdout.text, "FAIL\n");
    assert_eq!(first.rerun_of, None);

    let fix = EditPatch {
        changes: vec![EditChange::Update {
            path: "calc.sh".into(),
            hunks: vec![Hunk {
                old: "$1 - $2".into(),
                new: "$1 + $2".into(),
            }],
            move_to: None,
        }],
    };
    let fixed = session.edit(&gate, op("edit-2"), &fix, BUDGET).await;
    assert!(
        matches!(fixed.state, EditState::Applied { .. }),
        "{fixed:?}"
    );

    // The identical command under a new operation ID is a deliberate rerun
    // with a fresh result.
    let second = session
        .exec(&gate, op("run-2"), &test, BUDGET, never())
        .await;
    assert_eq!(second.state, ExecState::Exited { code: 0 });
    assert_eq!(second.stdout.text, "PASS\n");
    assert_eq!(second.rerun_of.as_deref(), Some("run-1"));
    assert!(!second.replay);
    assert_eq!(session.guest().reruns.load(Ordering::SeqCst), 1);

    // The same edit again under its old operation ID never applies twice:
    // the guest replays its old answer instead of running the helper again.
    let again = session.edit(&gate, op("edit-2"), &fix, BUDGET).await;
    assert!(again.replay);
    assert_eq!(again.state, fixed.state);
    assert_eq!(session.guest().reruns.load(Ordering::SeqCst), 1);
    let script = std::fs::read_to_string(session.guest().dir.join("calc.sh")).unwrap();
    assert_eq!(script, "add() { echo $(($1 + $2)); }\n");

    // Stale context is a conflict and changes nothing.
    let stale = session.edit(&gate, op("edit-3"), &fix, BUDGET).await;
    let EditState::Conflict { path, reason } = &stale.state else {
        panic!("{stale:?}");
    };
    assert_eq!(path, "calc.sh");
    assert!(reason.contains("does not match"));
}

#[tokio::test]
async fn a_repeated_operation_id_replays_instead_of_running_again() {
    let session = sandbox().await;
    let dir = session.guest().dir.clone();
    let args = cmd("echo once >> log; cat log");
    let first = session
        .exec(&allow(), op("op-1"), &args, BUDGET, never())
        .await;
    assert_eq!(first.stdout.text, "once\n");
    let replay = session
        .exec(&allow(), op("op-1"), &args, BUDGET, never())
        .await;
    assert!(replay.replay);
    assert_eq!(replay.stdout.text, "once\n");
    assert_eq!(std::fs::read_to_string(dir.join("log")).unwrap(), "once\n");

    // The same ID with other arguments is refused before the guest.
    let starts = session.guest().starts.load(Ordering::SeqCst);
    let other = session
        .exec(&allow(), op("op-1"), &cmd("rm log"), BUDGET, never())
        .await;
    assert!(matches!(other.state, ExecState::Refused { .. }));
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), starts);
    assert!(dir.join("log").exists());
}

/// A guest that loses the answer to every request, or lies.
struct Faulty {
    starts: AtomicUsize,
    answer: Option<Vec<u8>>,
}

#[async_trait]
impl Guest for Faulty {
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
        self.starts.fetch_add(1, Ordering::SeqCst);
        match &self.answer {
            None => Err(ClientError::Ambiguous { op }),
            Some(text) => Ok(Box::new(Canned {
                events: finished(&op, 0, text).into_iter(),
                replay: false,
            })),
        }
    }

    async fn cancel(&self, _op: OperationId) -> Result<bool, ClientError> {
        Ok(false)
    }
}

#[tokio::test]
async fn a_lost_response_is_never_replayed_by_itself() {
    let session = Session::new(Faulty {
        starts: AtomicUsize::new(0),
        answer: None,
    });
    let report = session
        .exec(&allow(), op("op-1"), &cmd("touch x"), BUDGET, never())
        .await;
    assert_eq!(report.state, ExecState::Lost);
    let patch = EditPatch {
        changes: vec![EditChange::Delete { path: "x".into() }],
    };
    let edit = session.edit(&allow(), op("op-2"), &patch, BUDGET).await;
    assert!(matches!(edit.state, EditState::Unknown { .. }), "{edit:?}");
    assert_eq!(session.guest().starts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_edit_answer_that_does_not_fit_the_patch_is_not_trusted() {
    let patch = EditPatch {
        changes: vec![EditChange::Delete { path: "x".into() }],
    };
    for answer in [
        r#"{"result":"applied","changed":[{"path":"../etc/passwd","action":"deleted"}]}"#,
        r#"{"result":"conflict","path":"elsewhere","reason":"r"}"#,
        r#"{"result":"applied","changed":[]}"#,
        "rm -rf /",
    ] {
        let session = Session::new(Faulty {
            starts: AtomicUsize::new(0),
            answer: Some(answer.as_bytes().to_vec()),
        });
        let report = session.edit(&allow(), op("op-1"), &patch, BUDGET).await;
        assert!(
            matches!(report.state, EditState::Unknown { .. }),
            "{answer}: {report:?}"
        );
    }
}

#[test]
fn tool_arguments_have_schemas_and_convert() {
    let schema = rig_core::schemars::schema_for!(ExecArgs);
    let text = serde_json::to_string(&schema).unwrap();
    assert!(text.contains("timeout_secs"));
    let args: EditArgs = serde_json::from_value(serde_json::json!({
        "changes": [
            {"op": "add", "path": "a", "content": "x"},
            {"op": "update", "path": "b", "hunks": [{"old": "o", "new": "n"}], "move_to": "c"},
            {"op": "delete", "path": "d"}
        ]
    }))
    .unwrap();
    let patch = EditPatch::from(args);
    assert!(patch.validate().is_ok());
    assert!(
        serde_json::from_value::<ExecArgs>(serde_json::json!({"command": "ls", "shell": true}))
            .is_err()
    );
}
