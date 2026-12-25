//! Disposable QEMU microVMs for sandboxed work.
//!
//! This is the foundation of the offline scratch sandbox. It builds the fixed
//! QEMU launch for one guest, refuses to start without KVM, and stops and
//! removes a guest's private files. Nothing here is reachable from a Slack
//! turn yet: authorization, the guest daemon, supervision and the tools come
//! in later changes.
//!
//! - [`qemu`] owns the launch arguments, the KVM preflight and teardown.
//! - [`qmp`] is the host's small, fixed QEMU Machine Protocol client.
//! - [`readiness`] reports whether this host and its guest image can run
//!   sandboxes, for `hoot check`. Sandbox tools are offered only when it is
//!   ready.
//!
//! See docs/sandbox.md for the KVM smoke test and the supported deployment.
pub mod qemu;
pub mod qmp;
pub mod readiness;

#[cfg(test)]
mod smoke;
