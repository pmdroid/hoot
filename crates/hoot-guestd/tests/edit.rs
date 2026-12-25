//! The edit helper end to end: the daemon runs the real `hoot-guestd edit`
//! binary as a command, and the client reads its answer.

use std::time::Duration;

use hoot_guestd::{Daemon, DaemonConfig};
use hoot_sandbox_protocol::client::{ClientConfig, GuestClient};
use hoot_sandbox_protocol::edit::{EDIT_COMMAND, EditChange, EditOutcome, EditPatch, Hunk};
use hoot_sandbox_protocol::{CommandSpec, GuestLimits, JobId, OperationId, Outcome};

fn edit_command(workspace: &std::path::Path, patch: &EditPatch) -> CommandSpec {
    CommandSpec {
        argv: vec![
            env!("CARGO_BIN_EXE_hoot-guestd").into(),
            EDIT_COMMAND.into(),
            "--workspace".into(),
            workspace.display().to_string(),
            serde_json::to_string(patch).unwrap(),
        ],
        cwd: None,
        env: vec![],
        timeout_ms: 10_000,
        output_limit: 64 * 1024,
    }
}

#[tokio::test]
async fn the_daemon_applies_an_edit_once() {
    let dir = std::env::temp_dir().join(format!("hoot-guestd-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    let daemon = Daemon::new(DaemonConfig {
        workspace: dir.clone(),
        limits: GuestLimits {
            max_output_limit: 1 << 20,
            max_timeout_ms: 30_000,
            max_concurrent: 4,
        },
        kill_grace: Duration::from_millis(300),
        ..DaemonConfig::default()
    });
    let (host, end) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move { daemon.serve(end).await });
    let client = GuestClient::connect(host, JobId::new("job").unwrap(), ClientConfig::default())
        .await
        .unwrap();

    let patch = EditPatch {
        changes: vec![
            EditChange::Update {
                path: "a.txt".into(),
                hunks: vec![Hunk {
                    old: "one".into(),
                    new: "two".into(),
                }],
                move_to: None,
            },
            EditChange::Add {
                path: "dir/b.txt".into(),
                content: "b\n".into(),
            },
        ],
    };
    let op = OperationId::new("edit-1").unwrap();
    let first = client
        .run(op.clone(), edit_command(&dir, &patch))
        .await
        .unwrap();
    assert_eq!(first.finished.outcome, Outcome::Exited { code: 0 });
    let outcome: EditOutcome = serde_json::from_slice(&first.stdout).unwrap();
    assert!(matches!(outcome, EditOutcome::Applied { ref changed } if changed.len() == 2));
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "two\n");
    assert_eq!(
        std::fs::read_to_string(dir.join("dir/b.txt")).unwrap(),
        "b\n"
    );

    // A retry of the same operation replays the answer and writes nothing.
    std::fs::write(dir.join("a.txt"), "changed since\n").unwrap();
    let again = client.run(op, edit_command(&dir, &patch)).await.unwrap();
    assert!(again.replay);
    assert_eq!(again.stdout, first.stdout);
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "changed since\n"
    );

    // A fresh operation against the changed file is a conflict.
    let stale = client
        .run(
            OperationId::new("edit-2").unwrap(),
            edit_command(&dir, &patch),
        )
        .await
        .unwrap();
    assert_eq!(stale.finished.outcome, Outcome::Exited { code: 1 });
    let outcome: EditOutcome = serde_json::from_slice(&stale.stdout).unwrap();
    assert!(matches!(outcome, EditOutcome::Conflict { ref path, .. } if path == "a.txt"));
    assert!(!dir.join("dir/b.txt.tmp").exists());
}

#[test]
fn the_edit_helper_refuses_bad_usage() {
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_hoot-guestd"))
        .args([EDIT_COMMAND, "--workspace"])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}
