//! `hoot-guestd`, the daemon inside a Hoot sandbox VM.
//!
//! The daemon serves the protocol in [`hoot_sandbox_protocol`] over the VM's
//! private virtio-serial port. It runs commands as an unprivileged user,
//! keeps a bounded amount of each command's output, and remembers each
//! operation so that a transport retry replays it instead of running it again.
//! It has no model client, no network service and no agent of its own.
//!
//! Memory stays bounded: frames are capped before they are read, each command
//! keeps at most its output limit per stream, only a fixed number of
//! operations keep their output, and a slow host only delays its own stream
//! while commands keep running and their extra output is counted and dropped.

pub mod device;
pub mod edit;
pub mod fs;
mod operation;
mod preview;
pub mod seed;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoot_sandbox_protocol::{
    ErrorBody, ErrorCode, ExecRequest, FrameError, GuestFrame, GuestLimits, HelloOk, HostFrame,
    InstanceId, JobId, MAX_FRAME_BYTES, MAX_PROTOCOL_VERSION, MAX_TEXT_CHARS, MIN_PROTOCOL_VERSION,
    OperationId, PollRequest, Request, RequestId, Response, read_frame, write_frame,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use operation::Operation;

/// How the daemon runs commands and how much it keeps.
#[derive(Clone, Debug)]
pub struct DaemonConfig {
    /// The default working directory, and the base for relative ones.
    pub workspace: PathBuf,
    /// `HOME` for commands. Defaults to the workspace.
    pub home: Option<PathBuf>,
    /// The uid and gid commands run as. `None` runs them as the daemon's own
    /// user, which only tests should do.
    pub run_as: Option<(u32, u32)>,
    pub limits: GuestLimits,
    /// Finished operations that keep their output. Older ones are dropped.
    pub max_retained_ops: usize,
    /// Dropped operations whose IDs and arguments are still remembered, so a
    /// replay of one is refused instead of run again.
    pub max_remembered_ops: usize,
    /// How long a timed-out or cancelled command has between SIGTERM and
    /// SIGKILL.
    pub kill_grace: Duration,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            workspace: PathBuf::from("/workspace"),
            home: None,
            run_as: None,
            limits: GuestLimits {
                max_output_limit: 1 << 20,
                max_timeout_ms: 60 * 60 * 1000,
                max_concurrent: 4,
            },
            max_retained_ops: 32,
            max_remembered_ops: 4096,
            kill_grace: Duration::from_secs(2),
        }
    }
}

/// How a session ended.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// The host closed the stream between frames.
    Closed,
    /// The session failed and was closed. The reason never includes commands
    /// or their output.
    Failed(String),
}

struct Registry {
    job: Option<JobId>,
    ops: HashMap<OperationId, Arc<Operation>>,
    order: VecDeque<OperationId>,
    remembered: HashMap<OperationId, [u8; 32]>,
    remembered_order: VecDeque<OperationId>,
}

/// The daemon. One per VM. Sessions come and go; operations outlive them.
pub struct Daemon {
    config: DaemonConfig,
    instance: InstanceId,
    registry: Mutex<Registry>,
}

enum Reply {
    One(Response),
    Stream(Response, Arc<Operation>),
}

type Handled = Result<Reply, ErrorBody>;

/// A frame and the session epoch it belongs to.
pub(crate) type Outgoing = (u64, GuestFrame);

/// Cuts text to the protocol's limit on a character boundary.
pub(crate) fn clip(mut text: String) -> String {
    if text.len() > MAX_TEXT_CHARS {
        let mut end = MAX_TEXT_CHARS;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn error(code: ErrorCode, message: impl Into<String>) -> ErrorBody {
    ErrorBody {
        code,
        message: clip(message.into()),
    }
}

fn conflict() -> ErrorBody {
    error(
        ErrorCode::OperationConflict,
        "the operation ID was used with different arguments",
    )
}

impl Daemon {
    pub fn new(config: DaemonConfig) -> Arc<Self> {
        let instance = InstanceId::new(uuid::Uuid::new_v4().simple().to_string())
            .expect("a UUID is a valid instance ID");
        Arc::new(Self {
            config,
            instance,
            registry: Mutex::new(Registry {
                job: None,
                ops: HashMap::new(),
                order: VecDeque::new(),
                remembered: HashMap::new(),
                remembered_order: VecDeque::new(),
            }),
        })
    }

    pub fn instance(&self) -> &InstanceId {
        &self.instance
    }

    /// Serves one session until the host closes it or breaks the protocol.
    /// Commands keep running after the session ends.
    pub async fn serve<S>(self: &Arc<Self>, stream: S) -> SessionEnd
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (mut reader, mut writer) = tokio::io::split(stream);
        // A virtio-serial port does not reliably tell the guest that the host
        // went away, so a new host connection can arrive inside this session.
        // It always starts with a hello, which starts a new epoch: the old
        // epoch's streams stop and its queued frames are dropped unsent.
        let epoch = Arc::new(AtomicU64::new(0));
        let (tx, mut rx) = mpsc::channel::<Outgoing>(32);
        let writer_task = {
            let epoch = epoch.clone();
            tokio::spawn(async move {
                while let Some((sent_in, frame)) = rx.recv().await {
                    if sent_in != epoch.load(Ordering::SeqCst) {
                        continue;
                    }
                    if write_frame(&mut writer, &frame, MAX_FRAME_BYTES)
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            })
        };
        let mut followers = JoinSet::new();
        let mut negotiated = false;
        let mut current: u64 = 0;
        let mut last_id: RequestId = 0;

        let end = loop {
            let frame = match read_frame::<_, HostFrame>(&mut reader, MAX_FRAME_BYTES).await {
                Ok(Some(frame)) => frame,
                Ok(None) => break SessionEnd::Closed,
                Err(FrameError::Io(failure)) => {
                    break SessionEnd::Failed(format!("transport error: {failure}"));
                }
                Err(FrameError::Truncated) => {
                    break SessionEnd::Failed("the stream ended inside a frame".into());
                }
                Err(failure) => {
                    let code = match failure {
                        FrameError::TooLarge { .. } => ErrorCode::FrameTooLarge,
                        _ => ErrorCode::MalformedFrame,
                    };
                    let reason = failure.to_string();
                    let _ = tx
                        .send((current, error_frame(0, error(code, reason.clone()))))
                        .await;
                    break SessionEnd::Failed(reason);
                }
            };
            let is_hello = matches!(frame.request, Request::Hello { .. });
            if is_hello && last_id != 0 {
                followers.abort_all();
                while followers.join_next().await.is_some() {}
                current += 1;
                epoch.store(current, Ordering::SeqCst);
                negotiated = false;
            } else if !is_hello && frame.id <= last_id || frame.id == 0 {
                let reason = format!("request {} after request {last_id}", frame.id);
                let body = error(ErrorCode::OutOfOrder, reason.clone());
                let _ = tx.send((current, error_frame(0, body))).await;
                break SessionEnd::Failed(reason);
            }
            last_id = frame.id;

            let result = match (negotiated, frame.request) {
                (
                    _,
                    Request::Hello {
                        min_version,
                        max_version,
                        job,
                    },
                ) => {
                    let result = self.hello(min_version, max_version, job);
                    negotiated = result.is_ok();
                    result
                }
                (false, _) => Err(error(ErrorCode::NotNegotiated, "say hello first")),
                (true, Request::Ping {}) => Ok(Reply::One(Response::Pong {})),
                (true, Request::Exec(request)) => self.exec(request),
                (true, Request::Poll(request)) => self.poll(request),
                (true, Request::Cancel { job, op }) => self.cancel(&job, &op),
            };

            let id = frame.id;
            match result {
                Ok(Reply::One(response)) => {
                    if tx
                        .send((current, GuestFrame { id, response }))
                        .await
                        .is_err()
                    {
                        break SessionEnd::Failed("the writer stopped".into());
                    }
                }
                Ok(Reply::Stream(response, op)) => {
                    if tx
                        .send((current, GuestFrame { id, response }))
                        .await
                        .is_err()
                    {
                        break SessionEnd::Failed("the writer stopped".into());
                    }
                    followers.spawn(operation::follow(op, id, current, tx.clone()));
                }
                Err(body) => {
                    // A failed hello or a request before one closes the
                    // session. Refusing one request does not.
                    let fatal = !negotiated;
                    let reason = body.message.clone();
                    let _ = tx.send((current, error_frame(id, body))).await;
                    if fatal {
                        break SessionEnd::Failed(reason);
                    }
                }
            }
        };

        // The streams of this session stop. Their commands keep running.
        followers.abort_all();
        while followers.join_next().await.is_some() {}
        drop(tx);
        // Give a final error frame a moment to reach the host.
        let _ = tokio::time::timeout(Duration::from_secs(2), writer_task).await;
        end
    }

    fn hello(&self, min_version: u16, max_version: u16, job: JobId) -> Handled {
        let low = min_version.max(MIN_PROTOCOL_VERSION);
        let high = max_version.min(MAX_PROTOCOL_VERSION);
        if low > high {
            return Err(error(
                ErrorCode::UnsupportedVersion,
                format!(
                    "the daemon speaks versions {MIN_PROTOCOL_VERSION} to {MAX_PROTOCOL_VERSION}, \
                     the host asked for {min_version} to {max_version}"
                ),
            ));
        }
        let mut registry = self.registry.lock().unwrap();
        match &registry.job {
            Some(bound) if bound != &job => {
                return Err(error(
                    ErrorCode::JobMismatch,
                    "this VM belongs to another job",
                ));
            }
            Some(_) => {}
            None => registry.job = Some(job),
        }
        Ok(Reply::One(Response::HelloOk(HelloOk {
            version: high,
            instance: self.instance.clone(),
            daemon: format!("hoot-guestd {}", env!("CARGO_PKG_VERSION")),
            limits: self.config.limits,
        })))
    }

    fn check_job(registry: &Registry, job: &JobId) -> Result<(), ErrorBody> {
        if registry.job.as_ref() == Some(job) {
            Ok(())
        } else {
            Err(error(
                ErrorCode::JobMismatch,
                "the request names another job",
            ))
        }
    }

    fn exec(&self, request: ExecRequest) -> Handled {
        let ExecRequest {
            job,
            op,
            instance,
            rerun_of,
            command,
            stream,
        } = request;
        if instance != self.instance {
            return Err(error(
                ErrorCode::InstanceMismatch,
                "the request expects another daemon instance",
            ));
        }
        command
            .validate(&self.config.limits)
            .map_err(|why| error(ErrorCode::InvalidRequest, why))?;
        let digest = command.digest();

        let mut registry = self.registry.lock().unwrap();
        Self::check_job(&registry, &job)?;

        if let Some(existing) = registry.ops.get(&op) {
            if existing.digest != digest {
                return Err(conflict());
            }
            let accepted = Response::Accepted {
                op: op.clone(),
                replay: true,
            };
            return Ok(if stream {
                Reply::Stream(accepted, existing.clone())
            } else {
                Reply::One(accepted)
            });
        }
        if let Some(remembered) = registry.remembered.get(&op) {
            return Err(if *remembered == digest {
                error(
                    ErrorCode::Expired,
                    "the operation's output was dropped; it will not run again",
                )
            } else {
                conflict()
            });
        }
        if let Some(original) = &rerun_of {
            let same = registry
                .ops
                .get(original)
                .map(|existing| existing.digest)
                .or_else(|| registry.remembered.get(original).copied());
            if same != Some(digest) {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    "a rerun must name an earlier operation with the same arguments",
                ));
            }
        }
        let running = registry
            .ops
            .values()
            .filter(|existing| !existing.is_finished())
            .count();
        if running >= self.config.limits.max_concurrent as usize {
            return Err(error(ErrorCode::Busy, "too many commands are running"));
        }

        let operation = Operation::start(op.clone(), digest, command, &self.config);
        registry.ops.insert(op.clone(), operation.clone());
        registry.order.push_back(op.clone());
        self.evict(&mut registry);

        let accepted = Response::Accepted { op, replay: false };
        Ok(if stream {
            Reply::Stream(accepted, operation)
        } else {
            Reply::One(accepted)
        })
    }

    /// Drops the output of the oldest finished operations past the limit and
    /// remembers their IDs and digests.
    fn evict(&self, registry: &mut Registry) {
        let mut index = 0;
        while registry.ops.len() > self.config.max_retained_ops && index < registry.order.len() {
            let id = registry.order[index].clone();
            if !registry.ops.get(&id).is_some_and(|op| op.is_finished()) {
                index += 1;
                continue;
            }
            registry.order.remove(index);
            if let Some(op) = registry.ops.remove(&id) {
                registry.remembered.insert(id.clone(), op.digest);
                registry.remembered_order.push_back(id);
            }
        }
        while registry.remembered_order.len() > self.config.max_remembered_ops {
            if let Some(id) = registry.remembered_order.pop_front() {
                registry.remembered.remove(&id);
            }
        }
    }

    fn lookup(&self, job: &JobId, op: &OperationId) -> Result<Arc<Operation>, ErrorBody> {
        let registry = self.registry.lock().unwrap();
        Self::check_job(&registry, job)?;
        if let Some(found) = registry.ops.get(op) {
            return Ok(found.clone());
        }
        Err(if registry.remembered.contains_key(op) {
            error(ErrorCode::Expired, "the operation's output was dropped")
        } else {
            error(ErrorCode::UnknownOperation, "no such operation")
        })
    }

    fn poll(&self, request: PollRequest) -> Handled {
        let operation = self.lookup(&request.job, &request.op)?;
        operation
            .poll(
                request.stdout_offset,
                request.stderr_offset,
                request.max_bytes,
            )
            .map(|result| Reply::One(Response::PollResult(result)))
            .map_err(|why| error(ErrorCode::InvalidRequest, why))
    }

    fn cancel(&self, job: &JobId, op: &OperationId) -> Handled {
        let operation = self.lookup(job, op)?;
        let already_finished = !operation.cancel();
        Ok(Reply::One(Response::CancelOk {
            op: op.clone(),
            already_finished,
        }))
    }
}

fn error_frame(id: RequestId, body: ErrorBody) -> GuestFrame {
    GuestFrame {
        id,
        response: Response::Error(body),
    }
}
