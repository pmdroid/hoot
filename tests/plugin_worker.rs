#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

fn worker(frame: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hoot"))
        .env_clear()
        .args(["--plugin-worker", &std::process::id().to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(frame).unwrap();
    child.wait_with_output().unwrap()
}

fn frame(source: &str, input: &str) -> Vec<u8> {
    let mut bytes = vec![1, 1];
    bytes.extend((source.len() as u32).to_be_bytes());
    bytes.extend((input.len() as u32).to_be_bytes());
    bytes.extend(source.as_bytes());
    bytes.extend(input.as_bytes());
    bytes
}

#[test]
fn rejects_bad_frames_before_recovering_in_a_fresh_process() {
    let valid = frame("globalThis.hootRun=x=>({ok:x})", "true");
    let mut trailing = valid.clone();
    trailing.push(0);
    for bad in [
        vec![],
        vec![1, 1],
        vec![2; 10],
        vec![1, 99, 0, 0, 0, 0, 0, 0, 0, 0],
        vec![1, 1, 255, 255, 255, 255, 0, 0, 0, 0],
        trailing,
        frame("throw Error('secret')", "{}"),
        frame("globalThis.hootRun=x=>x", "secret"),
    ] {
        let rejected = worker(&bad);
        assert!(rejected.stderr.is_empty());
        assert!(!rejected.status.success() || rejected.stdout == [1, 3]);
        let good = worker(&valid);
        assert!(good.status.success());
        assert_eq!(good.stdout, b"\x01\x00{\"ok\":true}");
        assert!(good.stderr.is_empty());
    }
}

#[test]
fn offline_admission_uses_the_same_executable() {
    use sha2::{Digest, Sha256};
    let path = "src/registry/queue.hoot";
    let pin = format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()));
    let output = Command::new(env!("CARGO_BIN_EXE_hoot"))
        .env_clear()
        .args(["check-bundle", path, &pin])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), pin);
    assert!(output.stderr.is_empty());
}

#[test]
fn parent_thread_loss_terminates_a_worker_even_with_stdin_open() {
    use std::{
        os::unix::process::ExitStatusExt,
        time::{Duration, Instant},
    };
    let mut child = std::thread::spawn(|| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hoot"))
            .env_clear()
            .args(["--plugin-worker", &std::process::id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Exceed pipe capacity so the child has entered its restricted read.
        // Leave the final byte pending and keep the writer on the test thread.
        let bytes = frame(&" ".repeat(2 << 19), "{}");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&bytes[..bytes.len() - 1])
            .unwrap();
        child
    })
    .join()
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.signal(), Some(libc::SIGKILL));
            return;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("orphaned worker");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
