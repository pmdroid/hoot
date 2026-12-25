//! QEMU microVM sandboxes for offline code execution.
//!
//! - [`readiness`] reports whether this host and its guest image can run
//!   sandboxes, for `hoot check`.
pub mod readiness;
