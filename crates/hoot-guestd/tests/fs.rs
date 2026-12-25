//! The read helper end to end: the daemon runs the real `hoot-guestd fs`
//! binary as a command, and the client checks its answer.

use std::time::Duration;

use hoot_guestd::{Daemon, DaemonConfig};
use hoot_sandbox_protocol::client::{ClientConfig, GuestClient};
use hoot_sandbox_protocol::fs::{FS_COMMAND, FsOutcome, FsRequest, MAX_FS_OUTPUT_BYTES};
use hoot_sandbox_protocol::{CommandSpec, GuestLimits, JobId, OperationId, Outcome};

fn fs_command(workspace: &std::path::Path, request: &FsRequest) -> CommandSpec {
    CommandSpec {
        argv: vec![
            env!("CARGO_BIN_EXE_hoot-guestd").into(),
            FS_COMMAND.into(),
            "--workspace".into(),
            workspace.display().to_string(),
            serde_json::to_string(request).unwrap(),
        ],
        cwd: None,
        env: vec![],
        timeout_ms: 10_000,
        output_limit: MAX_FS_OUTPUT_BYTES,
    }
}

#[tokio::test]
async fn the_daemon_reads_globs_and_greps() {
    let dir = std::env::temp_dir().join(format!("hoot-guestd-fs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/a.py"), "x = 1\nprint(x)\n").unwrap();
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

    let requests = [
        FsRequest::Glob {
            pattern: "**/*.py".into(),
            path: None,
            after: None,
        },
        FsRequest::Read {
            path: "src/a.py".into(),
            start_line: 2,
            end_line: None,
        },
        FsRequest::Grep {
            pattern: "print".into(),
            regex: false,
            case_insensitive: false,
            path: None,
            glob: None,
            context: 1,
            after: None,
        },
    ];
    let mut outcomes = Vec::new();
    for (n, request) in requests.iter().enumerate() {
        let op = OperationId::new(format!("fs-{n}")).unwrap();
        let ran = client.run(op, fs_command(&dir, request)).await.unwrap();
        assert_eq!(ran.finished.outcome, Outcome::Exited { code: 0 });
        let outcome: FsOutcome = serde_json::from_slice(&ran.stdout).unwrap();
        outcome.check(request).unwrap();
        outcomes.push(outcome);
    }
    let FsOutcome::Glob(glob) = &outcomes[0] else {
        panic!("{:?}", outcomes[0]);
    };
    assert_eq!(glob.paths, ["src/a.py"]);
    let FsOutcome::Read(read) = &outcomes[1] else {
        panic!("{:?}", outcomes[1]);
    };
    assert_eq!(read.text, "     2\tprint(x)\n");
    let FsOutcome::Grep(grep) = &outcomes[2] else {
        panic!("{:?}", outcomes[2]);
    };
    assert_eq!(grep.matches[0].line, 2);
    assert_eq!(grep.matches[0].before, ["x = 1"]);

    let outside = FsRequest::Read {
        path: "../etc/passwd".into(),
        start_line: 1,
        end_line: None,
    };
    let ran = client
        .run(
            OperationId::new("fs-out").unwrap(),
            fs_command(&dir, &outside),
        )
        .await
        .unwrap();
    assert_eq!(ran.finished.outcome, Outcome::Exited { code: 1 });
    let outcome: FsOutcome = serde_json::from_slice(&ran.stdout).unwrap();
    assert!(matches!(outcome, FsOutcome::Refused { .. }), "{outcome:?}");
}

#[test]
fn the_fs_helper_refuses_bad_usage() {
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_hoot-guestd"))
        .args([FS_COMMAND, "--workspace"])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}
