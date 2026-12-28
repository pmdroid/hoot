//! Disposable QEMU microVMs for sandboxed work.
//!
//! This supports offline scratch and repository workspaces. It builds the fixed
//! QEMU launch for one guest, refuses to start without KVM, and stops and
//! removes a guest's private files. Scratch disks can be explicitly shared
//! across authorized Slack turns through `volumes`.
//!
//! - [`cache`] keeps the verified runtime archives and npm packages that
//!   sandboxes may use, checked again on every use.
//! - [`files`] reads, lists, searches and edits workspace files, for `read`,
//!   `glob`, `workspace_grep`, `edit`, `write` and `patch`.
//! - [`images`] reads bounded workspace files for inspection and delivery.
//! - [`manager`] reserves host capacity and boots, confines, limits and
//!   stops each guest's QEMU, with [`cgroup`] and [`confine`].
//! - [`npm`] checks a host-pinned npm lockfile and lays out its verified
//!   tarballs for an offline `npm ci` in the guest.
//! - [`ops`] runs commands and applies file edits in an open sandbox, for
//!   `sandbox_exec` and `sandbox_edit`.
//! - [`policy`] decides who may open and use a sandbox and deliver its result.
//! - [`lease`] ties each VM to its run's lease, its authorization and its
//!   thread, records operations before they run and reaps what a restart left.
//! - [`live`] backs `sandbox_start` with this host's QEMU supervisor, each VM
//!   bound to its job's lease and checked again before every guest call.
//! - [`qemu`] owns the launch arguments, the KVM preflight and teardown.
//! - [`qmp`] is the host's small, fixed QEMU Machine Protocol client.
//! - [`repository`] collects changed files through the authorized guest session.
//! - [`seed`] loads an approved repository at a pinned revision into a
//!   fresh workspace, keeping credentials and the trusted manifest on the
//!   host.
//! - [`shell`] runs foreground and background commands for `shell`,
//!   `shell_output` and `shell_stop`, and keeps each sandbox's processes.
//! - [`tools`] binds `sandbox_start` and `sandbox_stop` to the job that
//!   calls them, and holds each attempt's open sandbox.
//! - [`toolset`] builds the read-only runtime disk a sandbox gets from
//!   verified cache entries, and reports what a start actually got.
//! - [`verify`] computes a repository sandbox's changes on the host, checks
//!   the patch against an independent baseline and seals it for delivery.
//! - [`runtimes`] selects a job's language runtimes from trusted inputs and
//!   a repository's pinned `mise.toml`, and resolves them to exact versions
//!   and digests from approved sources before the VM boots.
//! - [`readiness`] reports whether this host and its guest image can run
//!   sandboxes, for `hoot check`. Sandbox tools are offered only when it is
//!   ready.
//! - [`workspace`] reads `sandbox_open` and opens a run's empty scratch
//!   workspace on a fresh disk. Repository requests are refused.
//!
//! See docs/sandbox.md for the KVM smoke test and the supported deployment.
pub mod cache;
pub mod cgroup;
pub mod confine;
pub mod files;
mod history;
pub mod images;
pub mod lease;
pub mod live;
pub mod manager;
pub mod npm;
pub mod ops;
mod outbound;
pub mod policy;
pub(crate) mod preview;
mod provision;
pub mod qemu;
pub mod qmp;
pub mod readiness;
pub(crate) mod recycle;
pub mod repository;
pub mod runtimes;
pub mod seed;
pub mod shell;
pub(crate) mod stats;
pub mod tools;
pub mod toolset;
pub mod verify;
pub(crate) mod volumes;
pub mod workspace;

#[cfg(test)]
pub(crate) mod qualify;
#[cfg(test)]
mod smoke;
#[cfg(test)]
pub(crate) mod testing;
