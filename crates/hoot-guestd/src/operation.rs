//! One command: its process, its bounded output and its terminal state.

use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoot_sandbox_protocol::{
    Bytes, CommandSpec, Finished, GuestFrame, MAX_CHUNK_BYTES, OperationId, Outcome, OutputChunk,
    OutputSlice, PollResult, RequestId, Response, StreamKind, StreamSummary,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::{DaemonConfig, Outgoing, clip};

const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const STREAMS: [StreamKind; 2] = [StreamKind::Stdout, StreamKind::Stderr];

struct StreamBuf {
    data: Vec<u8>,
    total: u64,
    limit: usize,
}

impl StreamBuf {
    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        let room = self.limit.saturating_sub(self.data.len());
        self.data.extend_from_slice(&bytes[..room.min(bytes.len())]);
    }

    fn summary(&self) -> StreamSummary {
        let retained = self.data.len() as u64;
        StreamSummary {
            retained,
            total: self.total,
            truncated: self.total > retained,
        }
    }
}

struct Inner {
    streams: [StreamBuf; 2],
    finished: Option<Finished>,
}

pub(crate) struct Operation {
    pub(crate) op: OperationId,
    pub(crate) digest: [u8; 32],
    inner: Mutex<Inner>,
    changed: watch::Sender<u64>,
    cancel: watch::Sender<bool>,
    pub(crate) pgid: std::sync::atomic::AtomicI32,
    pub(crate) preview: watch::Sender<bool>,
}

impl Operation {
    /// Records the operation and starts its command. A command that cannot
    /// start still becomes a finished operation, so replaying it reports the
    /// same failure instead of trying again.
    pub(crate) fn start(
        op: OperationId,
        digest: [u8; 32],
        command: CommandSpec,
        config: &DaemonConfig,
    ) -> Arc<Self> {
        let limit = command.output_limit as usize;
        let operation = Arc::new(Self {
            op,
            digest,
            inner: Mutex::new(Inner {
                streams: [0, 1].map(|_| StreamBuf {
                    data: Vec::new(),
                    total: 0,
                    limit,
                }),
                finished: None,
            }),
            changed: watch::channel(0).0,
            cancel: watch::channel(false).0,
            pgid: Default::default(),
            preview: watch::channel(false).0,
        });
        tokio::spawn(run(operation.clone(), command, config.clone()));
        operation
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.inner.lock().unwrap().finished.is_some()
    }

    /// Asks the command to stop. Returns false when it had already finished.
    pub(crate) fn cancel(&self) -> bool {
        if self.is_finished() {
            return false;
        }
        self.cancel.send_replace(true);
        true
    }

    fn append(&self, index: usize, bytes: &[u8]) {
        self.inner.lock().unwrap().streams[index].push(bytes);
        self.changed.send_modify(|version| *version += 1);
    }

    fn finish(&self, outcome: Outcome, elapsed: Duration) {
        {
            let mut inner = self.inner.lock().unwrap();
            let finished = Finished {
                op: self.op.clone(),
                outcome,
                elapsed_ms: elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
                stdout: inner.streams[0].summary(),
                stderr: inner.streams[1].summary(),
            };
            inner.finished = Some(finished);
        }
        self.changed.send_modify(|version| *version += 1);
    }

    /// Reads retained output from the given offsets. An offset past the
    /// retained output is a stale or forged read and is refused.
    pub(crate) fn poll(
        &self,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, String> {
        let max = (max_bytes as usize).min(MAX_CHUNK_BYTES);
        let inner = self.inner.lock().unwrap();
        let mut slices = Vec::with_capacity(2);
        for (stream, offset) in inner.streams.iter().zip([stdout_offset, stderr_offset]) {
            if offset > stream.data.len() as u64 {
                return Err("the offset is past the retained output".into());
            }
            let start = offset as usize;
            let end = (start + max).min(stream.data.len());
            slices.push(OutputSlice {
                offset,
                data: Bytes(stream.data[start..end].to_vec()),
            });
        }
        let stderr = slices.pop().expect("two slices");
        let stdout = slices.pop().expect("two slices");
        Ok(PollResult {
            op: self.op.clone(),
            stdout,
            stderr,
            finished: inner.finished.clone(),
        })
    }

    /// The next chunk of each stream after the offsets, and the terminal
    /// state once every retained byte has been read.
    fn snapshot(&self, offsets: &[usize; 2]) -> (Vec<(usize, Vec<u8>)>, Option<Finished>) {
        let inner = self.inner.lock().unwrap();
        let mut chunks = Vec::new();
        for (index, stream) in inner.streams.iter().enumerate() {
            let start = offsets[index];
            if start < stream.data.len() {
                let end = (start + MAX_CHUNK_BYTES).min(stream.data.len());
                chunks.push((index, stream.data[start..end].to_vec()));
            }
        }
        let finished = if chunks.is_empty() {
            inner.finished.clone()
        } else {
            None
        };
        (chunks, finished)
    }
}

/// Pushes an operation's retained output from offset zero, then its live
/// output, then its terminal state, on one request of one session. A slow
/// host makes this wait; the command itself never waits for the host.
pub(crate) async fn follow(
    op: Arc<Operation>,
    id: RequestId,
    epoch: u64,
    tx: mpsc::Sender<Outgoing>,
) {
    let mut changes = op.changed.subscribe();
    let mut offsets = [0usize; 2];
    loop {
        changes.borrow_and_update();
        let (chunks, finished) = op.snapshot(&offsets);
        if chunks.is_empty() {
            if let Some(finished) = finished {
                let frame = GuestFrame {
                    id,
                    response: Response::Finished(finished),
                };
                let _ = tx.send((epoch, frame)).await;
                return;
            }
            if changes.changed().await.is_err() {
                return;
            }
            continue;
        }
        for (index, data) in chunks {
            let offset = offsets[index] as u64;
            offsets[index] += data.len();
            let frame = GuestFrame {
                id,
                response: Response::Output(OutputChunk {
                    op: op.op.clone(),
                    stream: STREAMS[index],
                    offset,
                    data: Bytes(data),
                }),
            };
            if tx.send((epoch, frame)).await.is_err() {
                return;
            }
        }
    }
}

async fn pump<R: AsyncRead + Unpin>(op: Arc<Operation>, index: usize, reader: Option<R>) {
    let Some(mut reader) = reader else {
        return;
    };
    let mut buf = vec![0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(read) => op.append(index, &buf[..read]),
        }
    }
}

fn signal_group(pgid: i32, signal: i32) {
    if pgid > 0 {
        // SAFETY: kill has no memory preconditions. ESRCH is expected once
        // the group is gone.
        unsafe {
            libc::kill(-pgid, signal);
        }
    }
}

fn outcome_of(status: ExitStatus) -> Outcome {
    match (status.code(), status.signal()) {
        (Some(code), _) => Outcome::Exited { code },
        (None, Some(signal)) => Outcome::Signaled { signal },
        (None, None) => Outcome::SpawnFailed {
            reason: "the process ended without an exit status".into(),
        },
    }
}

enum Stop {
    Exited(std::io::Result<ExitStatus>),
    TimedOut,
    Cancelled,
}

async fn run(op: Arc<Operation>, command: CommandSpec, config: DaemonConfig) {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(command.timeout_ms);

    let mut process = Command::new(&command.argv[0]);
    process
        .args(&command.argv[1..])
        .current_dir(match &command.cwd {
            Some(cwd) => config.workspace.join(cwd),
            None => config.workspace.clone(),
        })
        .env_clear()
        .env("PATH", DEFAULT_PATH)
        .env("HOME", config.home.as_ref().unwrap_or(&config.workspace))
        .env("LANG", "C.UTF-8")
        .envs(command.env.iter().map(|var| (&var.name, &var.value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    if let Some((uid, gid)) = config.run_as {
        // The standard library also clears supplementary groups when it
        // changes the uid as root.
        process.uid(uid).gid(gid);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe and touches no memory of the parent.
    unsafe {
        process.pre_exec(|| {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(failure) => {
            let outcome = Outcome::SpawnFailed {
                reason: clip(failure.to_string()),
            };
            op.finish(outcome, started.elapsed());
            return;
        }
    };
    let pgid = child.id().map_or(0, |pid| pid as i32);
    op.pgid.store(pgid, std::sync::atomic::Ordering::Release);
    let mut preview = op.preview.subscribe();
    let mut pumps = [
        tokio::spawn(pump(op.clone(), 0, child.stdout.take())),
        tokio::spawn(pump(op.clone(), 1, child.stderr.take())),
    ];

    let mut cancel = op.cancel.subscribe();
    let stop = tokio::select! {
        status = child.wait() => Stop::Exited(status),
        _ = async {
            tokio::select! {
                _ = sleep_until(deadline) => (),
                _ = async { let _=preview.wait_for(|active| *active).await; } => {
                    tokio::time::sleep(hoot_sandbox_protocol::preview::LIFETIME).await;
                }
            }
        } => Stop::TimedOut,
        _ = cancel.wait_for(|cancelled| *cancelled) => Stop::Cancelled,
    };
    let outcome = match stop {
        Stop::Exited(Ok(status)) => outcome_of(status),
        Stop::Exited(Err(failure)) => Outcome::SpawnFailed {
            reason: clip(format!("waiting for the process failed: {failure}")),
        },
        Stop::TimedOut | Stop::Cancelled => {
            signal_group(pgid, libc::SIGTERM);
            if timeout(config.kill_grace, child.wait()).await.is_err() {
                signal_group(pgid, libc::SIGKILL);
                let _ = child.wait().await;
            }
            if matches!(stop, Stop::TimedOut) {
                Outcome::TimedOut
            } else {
                Outcome::Cancelled
            }
        }
    };
    // Anything the command left behind in its group would hold the pipes open.
    signal_group(pgid, libc::SIGKILL);
    for pump in &mut pumps {
        if timeout(config.kill_grace, &mut *pump).await.is_err() {
            pump.abort();
        }
    }
    op.finish(outcome, started.elapsed());
}
