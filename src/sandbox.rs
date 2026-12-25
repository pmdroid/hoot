//! Disposable QEMU microVMs for sandboxed work.
//!
//! This is the foundation of the offline scratch sandbox. It builds the fixed
//! QEMU launch for one guest, refuses to start without KVM, and stops and
//! removes a guest's private files. Nothing here is reachable from a Slack
//! turn yet: the guest daemon, supervision and the tools come in later
//! changes.
//!
//! - [`policy`] decides who may open and use a sandbox and deliver its result.
//! - [`qemu`] owns the launch arguments, the KVM preflight and teardown.
//! - [`qmp`] is the host's small, fixed QEMU Machine Protocol client.
//!
//! See docs/sandbox.md for the KVM smoke test and the supported deployment.
pub mod policy;
pub mod qemu;
pub mod qmp;

#[cfg(test)]
mod smoke;
