//! The host side of the protocol.
//!
//! [`GuestClient`] runs over any byte stream, normally the per-VM Unix socket
//! that QEMU connects to the guest's virtio-serial port. It treats everything
//! the guest sends as untrusted: a response for a request that is not
//! pending, a response of the wrong kind, output out of order or over the
//! requested limit, or an inconsistent summary poisons the session, and every
//! call after that fails. The client only offers the operations of the
//! protocol. Nothing the guest sends makes the host run a command or touch a
//! host path.
//!
//! The client never sends a command twice by itself. When the connection
//! fails after an exec was sent but before the guest accepted it, the call
//! returns [`ClientError::Ambiguous`]. The caller may then call
//! [`GuestClient::resume`] on a new connection with the same operation ID: the
//! daemon replays the operation instead of running it again, and a restarted
//! daemon, which has lost its operations, is detected by its instance ID and
//! refused.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, mpsc};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout_at};

use crate::{
    CommandSpec, ErrorCode, ExecRequest, Finished, GuestFrame, GuestLimits, HostFrame, InstanceId,
    JobId, MAX_CHUNK_BYTES, MAX_FRAME_BYTES, MAX_PROTOCOL_VERSION, MAX_TEXT_CHARS,
    MIN_PROTOCOL_VERSION, OperationId, Outcome, PollRequest, PollResult, Request, RequestId,
    Response, StreamKind, StreamSummary, read_frame, write_frame,
};

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub min_version: u16,
    pub max_version: u16,
    /// How long the guest has to answer the hello.
    pub handshake_timeout: Duration,
    /// How long the guest has to answer a request that is not a command's
    /// output, including the acceptance of an exec.
    pub request_timeout: Duration,
    /// How long past a command's own deadline the host waits for its
    /// terminal state before giving up on the guest.
    pub deadline_grace: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            min_version: MIN_PROTOCOL_VERSION,
            max_version: MAX_PROTOCOL_VERSION,
            handshake_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(10),
            deadline_grace: Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    /// The versions do not overlap, or the guest's hello is unusable.
    Incompatible(String),
    /// The guest refused the request.
    Guest { code: ErrorCode, message: String },
    /// The guest broke the protocol. The session is closed.
    Untrusted(String),
    /// The connection is closed.
    Disconnected(String),
    /// The exec may or may not have started. It was not retried.
    Ambiguous { op: OperationId },
    /// The command was accepted, but the connection ended before its terminal
    /// state arrived. Poll or resume it on a new connection.
    Interrupted { op: OperationId, reason: String },
    /// The guest did not answer in time.
    Timeout,
    /// The command passed its deadline and the grace period without a
    /// terminal state.
    Deadline { op: OperationId },
    /// The request was refused before it was sent.
    InvalidRequest(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incompatible(why) => write!(f, "incompatible guest daemon: {why}"),
            Self::Guest { code, message } => {
                write!(f, "guest refused the request ({code}): {message}")
            }
            Self::Untrusted(why) => write!(f, "guest broke the protocol: {why}"),
            Self::Disconnected(why) => write!(f, "guest connection closed: {why}"),
            Self::Ambiguous { op } => write!(f, "operation {op} may or may not have started"),
            Self::Interrupted { op, reason } => {
                write!(
                    f,
                    "operation {op} was accepted, but its result was lost: {reason}"
                )
            }
            Self::Timeout => f.write_str("the guest did not answer in time"),
            Self::Deadline { op } => write!(f, "operation {op} passed its deadline"),
            Self::InvalidRequest(why) => write!(f, "invalid request: {why}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// What the guest said about itself in its hello.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestInfo {
    pub version: u16,
    pub instance: InstanceId,
    pub daemon: String,
    pub limits: GuestLimits,
}

/// One event on an exec stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecEvent {
    Output { stream: StreamKind, data: Vec<u8> },
    Finished(Finished),
}

/// The collected result of [`GuestClient::run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub finished: Finished,
    /// The guest replayed an operation it already had.
    pub replay: bool,
}

#[derive(Debug)]
enum Track {
    Hello,
    Ping,
    Exec {
        op: OperationId,
        stream: bool,
        output_limit: u64,
        accepted: bool,
        delivered: [u64; 2],
    },
    Poll {
        op: OperationId,
        offsets: [u64; 2],
        max_bytes: u64,
    },
    Cancel {
        op: OperationId,
    },
}

struct Pending {
    tx: mpsc::Sender<Response>,
    track: Track,
}

#[derive(Clone)]
struct Failure {
    untrusted: bool,
    reason: String,
}

#[derive(Default)]
struct State {
    pending: HashMap<RequestId, Pending>,
    failure: Option<Failure>,
    /// Set once the hello is answered. Until then frames for other requests
    /// are left over from an earlier connection and are dropped.
    ready: bool,
    stale: usize,
}

/// The most leftover frames dropped before the hello is answered.
const MAX_STALE_FRAMES: usize = 4096;

#[derive(Default)]
struct Shared {
    state: StdMutex<State>,
    writer: StdMutex<Option<AbortHandle>>,
}

impl Shared {
    fn fail(&self, untrusted: bool, reason: String) {
        let mut state = self.state.lock().unwrap();
        if state.failure.is_none() {
            state.failure = Some(Failure { untrusted, reason });
        }
        // Dropping the senders wakes every waiting call.
        state.pending.clear();
        drop(state);
        if let Some(writer) = self.writer.lock().unwrap().take() {
            writer.abort();
        }
    }

    fn closed_error(&self) -> ClientError {
        match self.state.lock().unwrap().failure.clone() {
            Some(Failure {
                untrusted: true,
                reason,
            }) => ClientError::Untrusted(reason),
            Some(Failure { reason, .. }) => ClientError::Disconnected(reason),
            None => ClientError::Disconnected("the request was dropped".into()),
        }
    }
}

struct Outbox {
    next_id: RequestId,
    tx: mpsc::Sender<HostFrame>,
}

/// A session with one guest daemon.
pub struct GuestClient {
    shared: Arc<Shared>,
    outbox: Mutex<Outbox>,
    job: JobId,
    info: GuestInfo,
    config: ClientConfig,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for GuestClient {
    fn drop(&mut self) {
        // Wakes exec handles that outlive the client.
        self.shared.fail(false, "the client was dropped".into());
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl fmt::Debug for GuestClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestClient")
            .field("job", &self.job)
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl GuestClient {
    /// Opens a session for `job` and performs the hello. Fails closed when the
    /// guest picks a version outside the configured range.
    pub async fn connect<S>(
        stream: S,
        job: JobId,
        config: ClientConfig,
    ) -> Result<Self, ClientError>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        if config.min_version > config.max_version {
            return Err(ClientError::InvalidRequest("empty version range".into()));
        }
        let (reader, writer) = tokio::io::split(stream);
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel(32);
        let writer_task = tokio::spawn(write_loop(writer, rx, shared.clone()));
        *shared.writer.lock().unwrap() = Some(writer_task.abort_handle());
        let reader_task = tokio::spawn(read_loop(reader, shared.clone()));

        let mut client = Self {
            shared,
            outbox: Mutex::new(Outbox {
                next_id: first_request_id(),
                tx,
            }),
            job: job.clone(),
            info: GuestInfo {
                version: 0,
                instance: InstanceId::new("pending").expect("valid placeholder"),
                daemon: String::new(),
                limits: GuestLimits {
                    max_output_limit: 0,
                    max_timeout_ms: 0,
                    max_concurrent: 0,
                },
            },
            config,
            tasks: [reader_task, writer_task],
        };

        let mut rx = client
            .send(
                Track::Hello,
                Request::Hello {
                    min_version: client.config.min_version,
                    max_version: client.config.max_version,
                    job,
                },
            )
            .await?;
        let until = Instant::now() + client.config.handshake_timeout;
        let hello = match client.recv(&mut rx, until).await {
            Ok(Response::HelloOk(hello)) => hello,
            Ok(_) => unreachable!("the reader only passes a hello answer"),
            Err(ClientError::Guest {
                code: ErrorCode::UnsupportedVersion,
                message,
            }) => {
                client.close("incompatible versions");
                return Err(ClientError::Incompatible(message));
            }
            Err(error) => {
                client.close("the hello failed");
                return Err(error);
            }
        };
        if hello.version < client.config.min_version || hello.version > client.config.max_version {
            client.close("incompatible versions");
            return Err(ClientError::Incompatible(format!(
                "the guest chose version {}, outside {}..={}",
                hello.version, client.config.min_version, client.config.max_version
            )));
        }
        if hello.limits.max_concurrent == 0 || hello.limits.max_timeout_ms == 0 {
            client.close("unusable limits");
            return Err(ClientError::Incompatible(
                "the guest advertised limits that allow no command".into(),
            ));
        }
        client.shared.state.lock().unwrap().ready = true;
        client.info = GuestInfo {
            version: hello.version,
            instance: hello.instance,
            daemon: clip(hello.daemon),
            limits: hello.limits,
        };
        Ok(client)
    }

    pub fn info(&self) -> &GuestInfo {
        &self.info
    }

    pub fn job(&self) -> &JobId {
        &self.job
    }

    /// Closes the session. Every later call fails.
    pub fn close(&self, reason: &str) {
        self.shared
            .fail(false, format!("closed by the host: {reason}"));
    }

    pub async fn ping(&self) -> Result<Duration, ClientError> {
        let started = Instant::now();
        let mut rx = self.send(Track::Ping, Request::Ping {}).await?;
        self.recv(&mut rx, started + self.config.request_timeout)
            .await?;
        Ok(started.elapsed())
    }

    /// Runs a new operation and streams its output.
    pub async fn exec(
        &self,
        op: OperationId,
        command: CommandSpec,
    ) -> Result<ExecHandle, ClientError> {
        self.start_exec(op, command, None, true).await
    }

    /// Sends an operation again after [`ClientError::Ambiguous`] or
    /// [`ClientError::Interrupted`]. `instance` is the daemon instance the
    /// first attempt went to. A different instance means the daemon
    /// restarted and may or may not have run the command, so the call fails
    /// without sending anything.
    pub async fn resume(
        &self,
        op: OperationId,
        command: CommandSpec,
        instance: &InstanceId,
    ) -> Result<ExecHandle, ClientError> {
        if instance != &self.info.instance {
            return Err(ClientError::Ambiguous { op });
        }
        self.start_exec(op, command, None, true).await
    }

    /// Runs the same command again on purpose, as a new operation.
    pub async fn rerun(
        &self,
        op: OperationId,
        rerun_of: OperationId,
        command: CommandSpec,
    ) -> Result<ExecHandle, ClientError> {
        if op == rerun_of {
            return Err(ClientError::InvalidRequest(
                "a rerun needs a new operation ID".into(),
            ));
        }
        self.start_exec(op, command, Some(rerun_of), true).await
    }

    /// Starts an operation without streaming. Read its output with
    /// [`GuestClient::poll`]. Returns whether the guest replayed it.
    pub async fn start(&self, op: OperationId, command: CommandSpec) -> Result<bool, ClientError> {
        let handle = self.start_exec(op, command, None, false).await?;
        Ok(handle.replay)
    }

    /// Starts the same command again on purpose, as a new operation, without
    /// streaming. Read its output with [`GuestClient::poll`].
    pub async fn start_rerun(
        &self,
        op: OperationId,
        rerun_of: OperationId,
        command: CommandSpec,
    ) -> Result<bool, ClientError> {
        if op == rerun_of {
            return Err(ClientError::InvalidRequest(
                "a rerun needs a new operation ID".into(),
            ));
        }
        let handle = self.start_exec(op, command, Some(rerun_of), false).await?;
        Ok(handle.replay)
    }

    /// Runs a new operation and collects its output.
    pub async fn run(
        &self,
        op: OperationId,
        command: CommandSpec,
    ) -> Result<ExecOutput, ClientError> {
        self.exec(op, command).await?.collect().await
    }

    async fn start_exec(
        &self,
        op: OperationId,
        command: CommandSpec,
        rerun_of: Option<OperationId>,
        stream: bool,
    ) -> Result<ExecHandle, ClientError> {
        command
            .validate(&self.info.limits)
            .map_err(ClientError::InvalidRequest)?;
        let sent = Instant::now();
        let deadline =
            sent + Duration::from_millis(command.timeout_ms) + self.config.deadline_grace;
        let track = Track::Exec {
            op: op.clone(),
            stream,
            output_limit: u64::from(command.output_limit),
            accepted: false,
            delivered: [0, 0],
        };
        let request = Request::Exec(ExecRequest {
            job: self.job.clone(),
            op: op.clone(),
            instance: self.info.instance.clone(),
            rerun_of,
            command,
            stream,
        });
        let mut rx = match self.send(track, request).await {
            Ok(rx) => rx,
            Err(ClientError::Disconnected(_)) => return Err(ClientError::Ambiguous { op }),
            Err(error) => return Err(error),
        };
        let until = (sent + self.config.request_timeout).min(deadline);
        let replay = match self.recv(&mut rx, until).await {
            Ok(Response::Accepted { replay, .. }) => replay,
            Ok(_) => unreachable!("the reader only passes acceptance first"),
            Err(error @ ClientError::Guest { .. }) => return Err(error),
            Err(_) => return Err(ClientError::Ambiguous { op }),
        };
        Ok(ExecHandle {
            shared: self.shared.clone(),
            op,
            rx,
            deadline,
            replay,
            done: !stream,
        })
    }

    /// Reads retained output from the given offsets. Never starts a command
    /// and never extends its deadline.
    pub async fn poll(
        &self,
        op: OperationId,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, ClientError> {
        let max_bytes = max_bytes.min(MAX_CHUNK_BYTES as u32);
        let track = Track::Poll {
            op: op.clone(),
            offsets: [stdout_offset, stderr_offset],
            max_bytes: u64::from(max_bytes),
        };
        let request = Request::Poll(PollRequest {
            job: self.job.clone(),
            op,
            stdout_offset,
            stderr_offset,
            max_bytes,
        });
        let mut rx = self.send(track, request).await?;
        match self
            .recv(&mut rx, Instant::now() + self.config.request_timeout)
            .await?
        {
            Response::PollResult(mut result) => {
                if let Some(finished) = &mut result.finished {
                    sanitize(finished);
                }
                Ok(result)
            }
            _ => unreachable!("the reader only passes a poll result"),
        }
    }

    /// Asks the guest to stop a command. Returns whether it had already
    /// finished.
    pub async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        let track = Track::Cancel { op: op.clone() };
        let request = Request::Cancel {
            job: self.job.clone(),
            op,
        };
        let mut rx = self.send(track, request).await?;
        match self
            .recv(&mut rx, Instant::now() + self.config.request_timeout)
            .await?
        {
            Response::CancelOk {
                already_finished, ..
            } => Ok(already_finished),
            _ => unreachable!("the reader only passes a cancel answer"),
        }
    }

    async fn send(
        &self,
        track: Track,
        request: Request,
    ) -> Result<mpsc::Receiver<Response>, ClientError> {
        // Holding the outbox keeps request IDs increasing in the order the
        // frames are written.
        let mut outbox = self.outbox.lock().await;
        let id = outbox.next_id;
        outbox.next_id += 1;
        let (tx, rx) = mpsc::channel(16);
        {
            let mut state = self.shared.state.lock().unwrap();
            if state.failure.is_some() {
                drop(state);
                return Err(self.shared.closed_error());
            }
            state.pending.insert(id, Pending { tx, track });
        }
        if outbox.tx.send(HostFrame { id, request }).await.is_err() {
            self.shared.state.lock().unwrap().pending.remove(&id);
            return Err(self.shared.closed_error());
        }
        Ok(rx)
    }

    async fn recv(
        &self,
        rx: &mut mpsc::Receiver<Response>,
        until: Instant,
    ) -> Result<Response, ClientError> {
        receive(&self.shared, rx, until).await
    }
}

async fn receive(
    shared: &Shared,
    rx: &mut mpsc::Receiver<Response>,
    until: Instant,
) -> Result<Response, ClientError> {
    match timeout_at(until, rx.recv()).await {
        Err(_) => Err(ClientError::Timeout),
        Ok(None) => Err(shared.closed_error()),
        Ok(Some(Response::Error(error))) => Err(ClientError::Guest {
            code: error.code,
            message: clip(error.message),
        }),
        Ok(Some(response)) => Ok(response),
    }
}

/// The stream of one accepted exec.
pub struct ExecHandle {
    shared: Arc<Shared>,
    op: OperationId,
    rx: mpsc::Receiver<Response>,
    deadline: Instant,
    replay: bool,
    done: bool,
}

impl fmt::Debug for ExecHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecHandle")
            .field("op", &self.op)
            .field("replay", &self.replay)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

impl ExecHandle {
    pub fn op(&self) -> &OperationId {
        &self.op
    }

    /// The guest already had this operation and did not start it again.
    pub fn replay(&self) -> bool {
        self.replay
    }

    /// The next event, or `None` after the terminal state.
    pub async fn next(&mut self) -> Result<Option<ExecEvent>, ClientError> {
        if self.done {
            return Ok(None);
        }
        let response = match receive(&self.shared, &mut self.rx, self.deadline).await {
            Ok(response) => response,
            Err(ClientError::Timeout) => {
                self.done = true;
                return Err(ClientError::Deadline {
                    op: self.op.clone(),
                });
            }
            Err(ClientError::Disconnected(reason) | ClientError::Untrusted(reason)) => {
                self.done = true;
                return Err(ClientError::Interrupted {
                    op: self.op.clone(),
                    reason,
                });
            }
            Err(error) => {
                self.done = true;
                return Err(error);
            }
        };
        match response {
            Response::Output(chunk) => Ok(Some(ExecEvent::Output {
                stream: chunk.stream,
                data: chunk.data.0,
            })),
            Response::Finished(mut finished) => {
                self.done = true;
                sanitize(&mut finished);
                Ok(Some(ExecEvent::Finished(finished)))
            }
            _ => unreachable!("the reader only passes output and the terminal state"),
        }
    }

    /// Reads the stream to its end. Memory stays within the command's output
    /// limit, which the client enforces.
    pub async fn collect(mut self) -> Result<ExecOutput, ClientError> {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        while let Some(event) = self.next().await? {
            match event {
                ExecEvent::Output {
                    stream: StreamKind::Stdout,
                    data,
                } => stdout.extend(data),
                ExecEvent::Output {
                    stream: StreamKind::Stderr,
                    data,
                } => stderr.extend(data),
                ExecEvent::Finished(finished) => {
                    return Ok(ExecOutput {
                        stdout,
                        stderr,
                        finished,
                        replay: self.replay,
                    });
                }
            }
        }
        Err(ClientError::Interrupted {
            op: self.op.clone(),
            reason: "the stream ended without a terminal state".into(),
        })
    }
}

async fn write_loop<W>(mut writer: W, mut rx: mpsc::Receiver<HostFrame>, shared: Arc<Shared>)
where
    W: AsyncWrite + Unpin,
{
    while let Some(frame) = rx.recv().await {
        if let Err(error) = write_frame(&mut writer, &frame, MAX_FRAME_BYTES).await {
            shared.fail(false, error.to_string());
            return;
        }
    }
    let _ = writer.shutdown().await;
}

async fn read_loop<R>(mut reader: R, shared: Arc<Shared>)
where
    R: AsyncRead + Unpin,
{
    let (untrusted, reason) = loop {
        let frame: GuestFrame = match read_frame(&mut reader, MAX_FRAME_BYTES).await {
            Ok(Some(frame)) => frame,
            Ok(None) => break (false, "the guest closed the connection".to_owned()),
            Err(crate::FrameError::Io(error)) => {
                break (false, format!("transport error: {error}"));
            }
            Err(error) => break (true, error.to_string()),
        };
        let dispatch = {
            let mut state = shared.state.lock().unwrap();
            if !state.ready && !state.pending.contains_key(&frame.id) {
                // A virtio-serial port can still hold frames the guest sent
                // to the previous connection.
                state.stale += 1;
                if state.stale > MAX_STALE_FRAMES {
                    break (
                        true,
                        "too many frames before the hello was answered".to_owned(),
                    );
                }
                continue;
            }
            if frame.id == 0 {
                match frame.response {
                    Response::Error(error) => {
                        break (
                            true,
                            format!(
                                "the guest reported a session error ({}): {}",
                                error.code,
                                clip(error.message)
                            ),
                        );
                    }
                    _ => break (true, "a response with request ID 0".to_owned()),
                }
            }
            let Some(entry) = state.pending.get_mut(&frame.id) else {
                break (
                    true,
                    format!("a response for request {} that is not pending", frame.id),
                );
            };
            match check(&mut entry.track, &frame.response) {
                Ok(terminal) => {
                    let tx = entry.tx.clone();
                    if terminal {
                        state.pending.remove(&frame.id);
                    }
                    tx
                }
                Err(why) => break (true, why),
            }
        };
        // A caller that stopped listening still has its responses checked.
        let _ = dispatch.send(frame.response).await;
    };
    shared.fail(untrusted, reason);
}

/// Checks one response against what its request allows. Returns whether the
/// response ends the request.
fn check(track: &mut Track, response: &Response) -> Result<bool, String> {
    if matches!(response, Response::Error(_)) {
        return Ok(true);
    }
    match (track, response) {
        (Track::Hello, Response::HelloOk(_)) => Ok(true),
        (Track::Ping, Response::Pong {}) => Ok(true),
        (
            Track::Exec {
                op,
                stream,
                accepted: accepted @ false,
                ..
            },
            Response::Accepted { op: got, .. },
        ) => {
            same_op(op, got)?;
            *accepted = true;
            Ok(!*stream)
        }
        (
            Track::Exec {
                op,
                stream: true,
                accepted: true,
                output_limit,
                delivered,
            },
            Response::Output(chunk),
        ) => {
            same_op(op, &chunk.op)?;
            let len = chunk.data.0.len() as u64;
            if len == 0 || len > MAX_CHUNK_BYTES as u64 {
                return Err(format!("an output chunk of {len} bytes"));
            }
            let index = stream_index(chunk.stream);
            if chunk.offset != delivered[index] {
                return Err(format!(
                    "output at offset {} when {} was next",
                    chunk.offset, delivered[index]
                ));
            }
            let end = delivered[index] + len;
            if end > *output_limit {
                return Err(format!(
                    "{end} bytes of output over the {output_limit} byte limit"
                ));
            }
            delivered[index] = end;
            Ok(false)
        }
        (
            Track::Exec {
                op,
                stream: true,
                accepted: true,
                output_limit,
                delivered,
            },
            Response::Finished(finished),
        ) => {
            same_op(op, &finished.op)?;
            check_summary(&finished.stdout, *output_limit, Some(delivered[0]))?;
            check_summary(&finished.stderr, *output_limit, Some(delivered[1]))?;
            Ok(true)
        }
        (
            Track::Poll {
                op,
                offsets,
                max_bytes,
            },
            Response::PollResult(result),
        ) => {
            same_op(op, &result.op)?;
            let slices = [&result.stdout, &result.stderr];
            for (slice, offset) in slices.iter().zip(offsets.iter()) {
                if slice.offset != *offset {
                    return Err("a poll result at the wrong offset".into());
                }
                if slice.data.0.len() as u64 > *max_bytes {
                    return Err("a poll result over the requested size".into());
                }
            }
            if let Some(finished) = &result.finished {
                same_op(op, &finished.op)?;
                for (slice, summary) in slices.iter().zip([&finished.stdout, &finished.stderr]) {
                    check_summary(summary, u64::MAX, None)?;
                    if slice.offset + slice.data.0.len() as u64 > summary.retained {
                        return Err("poll output past the retained length".into());
                    }
                }
            }
            Ok(true)
        }
        (Track::Cancel { op }, Response::CancelOk { op: got, .. }) => {
            same_op(op, got)?;
            Ok(true)
        }
        (track, response) => Err(format!(
            "an unexpected {} response for {}",
            response_name(response),
            track_name(track)
        )),
    }
}

fn same_op(expected: &OperationId, got: &OperationId) -> Result<(), String> {
    if expected == got {
        Ok(())
    } else {
        Err(format!(
            "a response for operation {got} instead of {expected}"
        ))
    }
}

fn check_summary(
    summary: &StreamSummary,
    limit: u64,
    delivered: Option<u64>,
) -> Result<(), String> {
    if summary.retained > limit || summary.total < summary.retained {
        return Err("an inconsistent output summary".into());
    }
    if summary.truncated != (summary.total > summary.retained) {
        return Err("an output summary with a wrong truncation flag".into());
    }
    if let Some(delivered) = delivered
        && summary.retained != delivered
    {
        return Err(format!(
            "a summary of {} retained bytes after {delivered} were sent",
            summary.retained
        ));
    }
    Ok(())
}

fn stream_index(stream: StreamKind) -> usize {
    match stream {
        StreamKind::Stdout => 0,
        StreamKind::Stderr => 1,
    }
}

fn response_name(response: &Response) -> &'static str {
    match response {
        Response::HelloOk(_) => "hello_ok",
        Response::Pong {} => "pong",
        Response::Accepted { .. } => "accepted",
        Response::Output(_) => "output",
        Response::Finished(_) => "finished",
        Response::PollResult(_) => "poll_result",
        Response::CancelOk { .. } => "cancel_ok",
        Response::Error(_) => "error",
    }
}

fn track_name(track: &Track) -> &'static str {
    match track {
        Track::Hello => "hello",
        Track::Ping => "ping",
        Track::Exec { .. } => "exec",
        Track::Poll { .. } => "poll",
        Track::Cancel { .. } => "cancel",
    }
}

fn sanitize(finished: &mut Finished) {
    if let Outcome::SpawnFailed { reason } = &mut finished.outcome {
        *reason = clip(std::mem::take(reason));
    }
}

/// The hello's request ID. Picked at random, so that answers left over from
/// an earlier connection on the same port cannot be taken for this one's.
fn first_request_id() -> RequestId {
    use std::hash::BuildHasher;
    let random = std::collections::hash_map::RandomState::new().hash_one(Instant::now());
    (random >> 32) + 1
}

/// Keeps guest text short and printable.
fn clip(text: String) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_CHARS)
        .collect()
}
