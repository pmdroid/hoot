use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::{InstanceId, JobId, MAX_ARGS, MAX_COMMAND_BYTES, MAX_ENV_VARS, OperationId};

/// Strictly increasing after each hello. Zero marks a guest error about the
/// connection as a whole.
pub type RequestId = u64;

/// A message from the host to the guest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostFrame {
    pub id: RequestId,
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Opens the session. Answered by [`Response::HelloOk`] or an error,
    /// after which the guest closes the session. A hello inside a session
    /// means the host reconnected: the guest stops that session's streams,
    /// drops their unsent frames and starts again, and request IDs count from
    /// this hello. The guest cannot always see the host disconnect on a
    /// virtio-serial port.
    Hello {
        min_version: u16,
        max_version: u16,
        job: JobId,
    },
    /// Answered by [`Response::Pong`]. A struct variant, so that unknown
    /// fields are refused as they are everywhere else.
    Ping {},
    /// Starts a command or replays one. Answered by [`Response::Accepted`],
    /// then, when `stream` is set, by [`Response::Output`] frames and one
    /// [`Response::Finished`].
    Exec(ExecRequest),
    /// Reads output that a command retained, from the given offsets.
    /// Answered by one [`Response::PollResult`]. Polling never starts a
    /// command again and never moves its deadline.
    Poll(PollRequest),
    /// Stops a running command. Answered by [`Response::CancelOk`]. The
    /// command's own terminal state follows on its stream or in a poll.
    Cancel { job: JobId, op: OperationId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecRequest {
    pub job: JobId,
    pub op: OperationId,
    /// The daemon instance the host expects. A restarted daemon has lost its
    /// operations, so it refuses the request instead of running it again.
    pub instance: InstanceId,
    /// Marks a deliberate rerun of an earlier operation with the same
    /// arguments. `op` must then be new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_of: Option<OperationId>,
    pub command: CommandSpec,
    /// Push output and the terminal state on this request. When false the
    /// host reads them with [`Request::Poll`].
    pub stream: bool,
}

/// What to run. Two requests with the same operation ID must carry the same
/// spec, compared by [`CommandSpec::digest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    /// The program and its arguments. No shell is involved unless argv names
    /// one.
    pub argv: Vec<String>,
    /// Relative paths are taken from the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvVar>,
    /// The deadline, counted from when the command starts.
    pub timeout_ms: u64,
    /// The most bytes kept from each of stdout and stderr. Output past it is
    /// counted and dropped, and the stream is marked truncated.
    pub output_limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvVar {
    pub name: String,
    pub value: String,
}

impl CommandSpec {
    /// A digest of every field, used to tell a replay from a conflicting reuse
    /// of the same operation ID.
    pub fn digest(&self) -> [u8; 32] {
        let encoded = serde_json::to_vec(self).expect("a command spec always serializes");
        Sha256::digest(&encoded).into()
    }

    /// Checks the shape of the spec against the protocol's fixed bounds and
    /// the guest's advertised limits.
    pub fn validate(&self, limits: &GuestLimits) -> Result<(), String> {
        if self.argv.is_empty() || self.argv[0].is_empty() {
            return Err("argv must name a program".into());
        }
        if self.argv.len() > MAX_ARGS {
            return Err(format!("argv has more than {MAX_ARGS} entries"));
        }
        if self.env.len() > MAX_ENV_VARS {
            return Err(format!("env has more than {MAX_ENV_VARS} variables"));
        }
        let mut size = 0usize;
        for arg in &self.argv {
            if arg.contains('\0') {
                return Err("argv contains a NUL byte".into());
            }
            size += arg.len() + 1;
        }
        if let Some(cwd) = &self.cwd {
            if cwd.is_empty() || cwd.contains('\0') {
                return Err("cwd is empty or contains a NUL byte".into());
            }
            size += cwd.len();
        }
        for var in &self.env {
            let mut chars = var.name.bytes();
            let first_ok = chars
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
            if !first_ok
                || var.name.len() > 128
                || !chars.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err("an environment variable name is invalid".into());
            }
            if var.value.contains('\0') {
                return Err("an environment variable value contains a NUL byte".into());
            }
            size += var.name.len() + var.value.len() + 2;
        }
        if size > MAX_COMMAND_BYTES {
            return Err(format!(
                "the command is larger than {MAX_COMMAND_BYTES} bytes"
            ));
        }
        if self.timeout_ms == 0 || self.timeout_ms > limits.max_timeout_ms {
            return Err(format!(
                "timeout_ms must be between 1 and {}",
                limits.max_timeout_ms
            ));
        }
        if self.output_limit > limits.max_output_limit {
            return Err(format!(
                "output_limit must be at most {}",
                limits.max_output_limit
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollRequest {
    pub job: JobId,
    pub op: OperationId,
    pub stdout_offset: u64,
    pub stderr_offset: u64,
    /// The most bytes to return per stream, capped at
    /// [`crate::MAX_CHUNK_BYTES`].
    pub max_bytes: u32,
}

/// A message from the guest to the host. Untrusted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestFrame {
    pub id: RequestId,
    pub response: Response,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    HelloOk(HelloOk),
    Pong {},
    Accepted {
        op: OperationId,
        /// The daemon already had this operation and did not start it again.
        replay: bool,
    },
    Output(OutputChunk),
    Finished(Finished),
    PollResult(PollResult),
    CancelOk {
        op: OperationId,
        already_finished: bool,
    },
    Error(ErrorBody),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloOk {
    pub version: u16,
    pub instance: InstanceId,
    /// The daemon's name and version, for logs only.
    pub daemon: String,
    pub limits: GuestLimits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestLimits {
    pub max_output_limit: u32,
    pub max_timeout_ms: u64,
    pub max_concurrent: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Stdout,
    Stderr,
}

/// Output pushed on an exec stream. Offsets count retained bytes and must be
/// contiguous per stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputChunk {
    pub op: OperationId,
    pub stream: StreamKind,
    pub offset: u64,
    pub data: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finished {
    pub op: OperationId,
    pub outcome: Outcome,
    pub elapsed_ms: u64,
    pub stdout: StreamSummary,
    pub stderr: StreamSummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamSummary {
    /// Bytes kept, at most the command's `output_limit`.
    pub retained: u64,
    /// Bytes the command wrote.
    pub total: u64,
    /// True exactly when `total` is larger than `retained`.
    pub truncated: bool,
}

/// The terminal state of a command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    Exited { code: i32 },
    Signaled { signal: i32 },
    TimedOut,
    Cancelled,
    SpawnFailed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSlice {
    pub offset: u64,
    pub data: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollResult {
    pub op: OperationId,
    pub stdout: OutputSlice,
    pub stderr: OutputSlice,
    /// Present once the command has ended. All retained output is then final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<Finished>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The versions do not overlap. The session closes.
    UnsupportedVersion,
    /// A request came before the hello. The session closes.
    NotNegotiated,
    /// A frame did not decode. The session closes.
    MalformedFrame,
    /// A frame was larger than the limit. The session closes.
    FrameTooLarge,
    /// A request ID did not increase. The session closes.
    OutOfOrder,
    /// The request names another job than the one the daemon is bound to.
    JobMismatch,
    /// The request expects another daemon instance.
    InstanceMismatch,
    /// The daemon does not know the operation.
    UnknownOperation,
    /// The daemon dropped the operation's output to stay within its bounds.
    /// It will not run the operation again.
    Expired,
    /// The operation ID was used before with different arguments.
    OperationConflict,
    /// Too many commands are running.
    Busy,
    /// The request is well formed but not acceptable, such as an offset past
    /// the retained output.
    InvalidRequest,
    Internal,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = serde_json::to_value(self)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        f.write_str(&text)
    }
}

/// Binary data, sent as standard Base64.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({} bytes)", self.0.len())
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text.as_bytes())
            .map(Bytes)
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MAX_CHUNK_BYTES, MAX_FRAME_BYTES};

    fn spec() -> CommandSpec {
        CommandSpec {
            argv: vec!["echo".into(), "hi".into()],
            cwd: None,
            env: vec![],
            timeout_ms: 1000,
            output_limit: 1024,
        }
    }

    fn limits() -> GuestLimits {
        GuestLimits {
            max_output_limit: 1 << 20,
            max_timeout_ms: 60_000,
            max_concurrent: 4,
        }
    }

    #[test]
    fn frames_round_trip_with_tags() {
        let frame = HostFrame {
            id: 7,
            request: Request::Exec(ExecRequest {
                job: JobId::new("job").unwrap(),
                op: OperationId::new("op").unwrap(),
                instance: InstanceId::new("i").unwrap(),
                rerun_of: None,
                command: spec(),
                stream: true,
            }),
        };
        let text = serde_json::to_string(&frame).unwrap();
        assert!(text.contains("\"type\":\"exec\""));
        assert_eq!(serde_json::from_str::<HostFrame>(&text).unwrap(), frame);
    }

    #[test]
    fn unknown_fields_are_refused() {
        let text = r#"{"id":1,"request":{"type":"ping","extra":1}}"#;
        assert!(serde_json::from_str::<HostFrame>(text).is_err());
        let text = r#"{"id":1,"response":{"type":"pong"},"x":2}"#;
        assert!(serde_json::from_str::<GuestFrame>(text).is_err());
        let text = r#"{"id":1,"request":{"type":"exec","job":"j","op":"o","instance":"i",
            "command":{"argv":["a"],"timeout_ms":1,"output_limit":1,"shell":true},"stream":true}"#;
        assert!(serde_json::from_str::<HostFrame>(text).is_err());
    }

    #[test]
    fn digest_tells_specs_apart() {
        let mut other = spec();
        assert_eq!(spec().digest(), other.digest());
        other.timeout_ms += 1;
        assert_ne!(spec().digest(), other.digest());
    }

    #[test]
    fn validate_bounds_commands() {
        assert!(spec().validate(&limits()).is_ok());
        let mut bad = spec();
        bad.argv.clear();
        assert!(bad.validate(&limits()).is_err());
        let mut bad = spec();
        bad.timeout_ms = 0;
        assert!(bad.validate(&limits()).is_err());
        let mut bad = spec();
        bad.output_limit = (1 << 20) + 1;
        assert!(bad.validate(&limits()).is_err());
        let mut bad = spec();
        bad.env.push(EnvVar {
            name: "1BAD".into(),
            value: String::new(),
        });
        assert!(bad.validate(&limits()).is_err());
        let mut bad = spec();
        bad.argv.push("x".repeat(MAX_COMMAND_BYTES));
        assert!(bad.validate(&limits()).is_err());
    }

    #[test]
    fn a_full_poll_result_fits_in_a_frame() {
        let slice = |offset| OutputSlice {
            offset,
            data: Bytes(vec![0xff; MAX_CHUNK_BYTES]),
        };
        let frame = GuestFrame {
            id: u64::MAX,
            response: Response::PollResult(PollResult {
                op: OperationId::new("o".repeat(64)).unwrap(),
                stdout: slice(u64::MAX),
                stderr: slice(u64::MAX),
                finished: Some(Finished {
                    op: OperationId::new("o".repeat(64)).unwrap(),
                    outcome: Outcome::SpawnFailed {
                        reason: "r".repeat(crate::MAX_TEXT_CHARS),
                    },
                    elapsed_ms: u64::MAX,
                    stdout: StreamSummary {
                        retained: u64::MAX,
                        total: u64::MAX,
                        truncated: true,
                    },
                    stderr: StreamSummary {
                        retained: u64::MAX,
                        total: u64::MAX,
                        truncated: true,
                    },
                }),
            }),
        };
        assert!(serde_json::to_vec(&frame).unwrap().len() < MAX_FRAME_BYTES);
    }
}
