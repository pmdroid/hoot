//! The protocol between Hoot and `hoot-guestd`, the daemon inside a sandbox VM.
//!
//! The host reaches the daemon through a private per-VM Unix socket that QEMU
//! backs with a named virtio-serial port ([`PORT_NAME`]). QMP stays on its own
//! socket and never carries this protocol.
//!
//! Every message is one frame: a four-byte big-endian length followed by that
//! many bytes of JSON. Frames larger than [`MAX_FRAME_BYTES`] are refused
//! before anything is allocated. The host sends [`HostFrame`]s with strictly
//! increasing request IDs and the guest answers with [`GuestFrame`]s that
//! carry the ID of the request they belong to.
//!
//! A session opens with [`Request::Hello`]. The daemon picks the highest
//! version both sides support and binds itself to the job on its first hello.
//! Either side closes the session when the versions do not overlap.
//!
//! Commands are identified by an [`OperationId`] that stays the same across
//! transport retries. Sending the same operation again replays it: the daemon
//! returns the same output without running the command a second time. A
//! deliberate rerun uses a new operation ID and may name the earlier one in
//! `rerun_of`. Reusing an operation ID with different arguments is refused.
//!
//! The [`client`] module is the host side. It treats every guest response as
//! untrusted and exposes only the operations of this protocol, never generic
//! host commands or host paths.

pub mod client;
pub mod edit;
mod frame;
pub mod fs;
mod ids;
mod message;
pub mod outbound;
pub mod preview;
pub mod seed;

pub use frame::{
    FrameError, decode_frame, encode_frame, read_frame, read_frame_bytes, write_frame,
};
pub use ids::{InstanceId, InvalidId, JobId, MAX_ID_LEN, OperationId};
pub use message::{
    Bytes, CommandSpec, EnvVar, ErrorBody, ErrorCode, ExecRequest, Finished, GuestFrame,
    GuestLimits, HelloOk, HostFrame, Outcome, OutputChunk, OutputSlice, PollRequest, PollResult,
    Request, RequestId, Response, StreamKind, StreamSummary,
};

/// The protocol version this build speaks natively.
pub const PROTOCOL_VERSION: u16 = 1;
/// The oldest version this build accepts.
pub const MIN_PROTOCOL_VERSION: u16 = 1;
/// The newest version this build accepts.
pub const MAX_PROTOCOL_VERSION: u16 = 1;

/// The name of the virtio-serial port. Inside the guest it appears as
/// `/dev/virtio-ports/org.hoot.guestd.0`.
pub const PORT_NAME: &str = "org.hoot.guestd.0";

/// The largest frame either side sends or accepts, header excluded.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// The most raw output bytes in one [`Response::Output`] frame, and the most
/// per stream in one [`Response::PollResult`]. Base64 and JSON keep two such
/// slices well inside [`MAX_FRAME_BYTES`].
pub const MAX_CHUNK_BYTES: usize = 16 * 1024;

/// The most bytes of arguments, working directory and environment together in
/// one command. Keeps every request well inside a frame.
pub const MAX_COMMAND_BYTES: usize = 32 * 1024;

/// The most argv entries in one command.
pub const MAX_ARGS: usize = 1024;

/// The most environment variables in one command.
pub const MAX_ENV_VARS: usize = 256;

/// The longest free-text message (error messages, the daemon name) a client
/// keeps from the guest. Longer guest text is cut.
pub const MAX_TEXT_CHARS: usize = 512;
