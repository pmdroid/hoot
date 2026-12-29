//! `sandbox_start` and `sandbox_stop`, bound to the Hoot job that calls them.
//!
//! [`Sandboxes`] is this worker's table of open sandboxes. It holds at most
//! one sandbox per claimed attempt, keyed by the run and the lease token the
//! host claimed it under, never by anything the model says. Every tool that
//! works in a sandbox (the file tools and the shell tools) reaches it through
//! [`Sandboxes::sandbox`] with the host's own [`Key`], so a call cannot name
//! another run's VM, an earlier attempt's VM or a VM by ID.
//!
//! - `sandbox_start` with no arguments starts a scratch workspace with
//!   no repository, network or credential. A repeated start in the same
//!   attempt returns the same workspace. A start that asks for another target
//!   is refused. A repository needs its own grant and is pinned before boot.
//!   Arguments that pick a VM, a disk or a host are refused.
//! - Each start checks the sandbox policy, and every later operation asks the
//!   [`Gate`] again through [`super::ops::Session`], so a lost lease, a paused
//!   channel or a sandbox turned off stops the next call.
//! - `sandbox_stop` stops the VM and discards its runtime. It is idempotent.
//!   [`Sandboxes::finish`] does the same for every sandbox of a run when its
//!   attempt ends, however it ends: completed, cancelled, revoked or expired.
//!   A stop that fails is tried again when the run finishes.
//! - Nothing here runs a command on the host. The [`Lifecycle`] is the VM
//!   supervisor's narrow side: start one VM, and stop it.
//!
//! Until a supervisor installs a [`Lifecycle`] with [`Sandboxes::install`],
//! the tools are not offered at all.
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use hoot_sandbox_protocol::client::ClientError;
use hoot_sandbox_protocol::{CommandSpec, GuestLimits, OperationId, PollResult};
use serde_json::{Value, json};
use uuid::Uuid;

use super::ops::{GUEST_WORKSPACE, Gate, Guest, GuestRun, Session};
use super::policy::{self, Action, Decision, Mode};
use super::shell::Processes;
use super::{repository::Repository, seed, verify};
use crate::{App, Job};

/// The tool that starts the workspace.
pub const START: &str = "sandbox_start";
/// The tool that stops it.
pub const STOP: &str = "sandbox_stop";
/// The shell commands run with.
pub const SHELL: &str = "/bin/sh";
/// A chat turn's start while an Implementer job holds the thread's VM.
pub const IMPLEMENTER_HOLDS: &str = "implementer_holds_sandbox";
/// A start while another VM of the thread, not an Implementer job's, is not
/// yet proven stopped.
pub const THREAD_BUSY: &str = "thread_sandbox_busy";
/// Calls of each tool one run may make. A start after the first only reports
/// the open workspace, so a few are enough.
pub const MAX_CALLS: usize = crate::limits::UNBOUNDED;

/// One claimed attempt of a run. A reclaimed run gets a new token and so a
/// new workspace: an earlier attempt's sandbox is never reached again.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    pub run: Uuid,
    pub token: Uuid,
}

impl Key {
    pub fn of(job: &Job) -> Self {
        Self {
            run: job.id,
            token: job.token,
        }
    }
}

/// What a sandbox works on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    /// A writable workspace without a repository.
    Scratch,
    /// A repository authorized by the broker.
    Repository,
}

impl Target {
    fn mode(self) -> Mode {
        match self {
            Self::Scratch => Mode::Scratch,
            Self::Repository => Mode::Repository,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryArgs {
    pub repository: String,
    pub revision: Option<String>,
    pub provider: Option<String>,
}

/// What the supervisor is asked to start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Start {
    pub run: Uuid,
    pub token: Uuid,
    pub channel: String,
    pub thread: String,
    pub target: Target,
    pub repository: Option<RepositoryArgs>,
    /// A resume is never allowed to create an empty replacement.
    pub require_saved: bool,
    pub tools: Vec<(String, String)>,
    /// Attempt-local disk handle. The supervisor resolves saved storage from the lease.
    pub disk: Uuid,
}

/// A started VM.
pub struct Started {
    pub repository: Option<Arc<Repository>>,
    /// The supervisor's ID for the VM. Never shown to the model.
    pub vm: String,
    /// The guest daemon, connected.
    pub guest: Arc<dyn Guest>,
    /// The runtimes the booted image's manifest lists, name to version.
    pub runtimes: BTreeMap<String, String>,
    pub provisioned: super::toolset::Inventory,
    pub outbound: bool,
    pub downloads: Arc<AtomicU64>,
}

/// The VM supervisor, as far as starting and stopping a workspace needs it.
/// `Sandboxes` in PR 377's workspace module and the manager of PR 382 are
/// meant to implement this.
#[async_trait]
pub trait Lifecycle: Send + Sync {
    /// A capable supervisor checks the lease and broker before it seeds.
    fn repositories(&self) -> bool {
        false
    }

    /// Boot a VM for `start` with no host
    /// share, credential or network card, and connect to its daemon. `owner`
    /// is the claimed job the start is for, when the policy has one.
    async fn start(&self, start: &Start, owner: Option<Owner<'_>>) -> anyhow::Result<Started>;
    /// Stop the VM and every process in it, and discard its runtime
    /// files. `Ok` means the guest is gone.
    async fn stop(&self, vm: &str) -> anyhow::Result<()>;

    async fn preview(
        &self,
        _vm: &str,
        _job: &Job,
        _op: &OperationId,
        _port: u16,
        _revision: i64,
    ) -> anyhow::Result<String> {
        anyhow::bail!("preview unavailable")
    }
}

/// The claimed job a start is for, for a supervisor that binds the VM to the
/// job's lease.
#[derive(Clone, Copy)]
pub enum Owner<'a> {
    /// A chat run, with the sandbox revision it was offered the sandbox
    /// under.
    Run { job: &'a Job, offered: i64 },
    /// A background Implementer job, under the revisions it was admitted
    /// with.
    Implementer(&'a super::lease::JobLease),
}

impl Owner<'_> {
    /// The run or job ID and the lease token the start must carry.
    pub fn key(&self) -> Key {
        match self {
            Self::Run { job, .. } => Key::of(job),
            Self::Implementer(lease) => Key {
                run: lease.job,
                token: lease.token,
            },
        }
    }
}

/// A start the supervisor refused before anything booted, with a fixed
/// reason the tool result names. Any other start error is a failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Refusal(pub &'static str);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "sandbox start refused: {}", self.0)
    }
}

impl std::error::Error for Refusal {}

const HISTORY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

async fn fetch_history(open: &Open, policy: &dyn Policy, binding: &seed::Binding) {
    let limits = open.session.guest().limits();
    let repository = &binding.target.repository;
    let public = format!("{}/{repository}.git", super::git::ORIGIN);
    let guarded = format!("{}{repository}.git", super::git::HOST);
    let command = CommandSpec {
        argv: super::history::fetch(&public, &guarded, &binding.commit),
        cwd: None,
        env: vec![],
        timeout_ms: super::ops::timeout_ms(None, HISTORY_TIMEOUT, HISTORY_TIMEOUT, &limits),
        output_limit: limits.max_output_limit.min(4096),
    };
    let Ok(op) = OperationId::new(format!("history-{}", Uuid::new_v4().simple())) else {
        return;
    };
    if !matches!(
        open.session.run_helper(policy, &op, command).await,
        super::files::HelperRun::Done { code: 0, .. }
    ) {
        tracing::info!(event = "sandbox.history", outcome = "unavailable");
    }
}

/// The host's decisions for one claimed job.
#[async_trait]
pub trait Policy: Gate {
    /// May the job open a sandbox on `mode`? Audited.
    async fn open(&self, mode: Mode) -> Decision;
    /// The claimed job, when this policy decides for one.
    fn owner(&self) -> Option<Owner<'_>> {
        None
    }
}

/// The production policy: [`policy::open`] and [`policy::recheck`] for a
/// claimed run, offered the sandbox under sandbox revision `offered`.
pub struct JobPolicy<'a> {
    pub app: &'a App,
    pub job: &'a Job,
    pub offered: i64,
}

#[async_trait]
impl Gate for JobPolicy<'_> {
    async fn allow(&self, action: Action) -> Decision {
        policy::recheck(self.app, self.job, action).await
    }
}

#[async_trait]
impl Policy for JobPolicy<'_> {
    async fn open(&self, mode: Mode) -> Decision {
        policy::open(self.app, self.job, mode, self.offered).await
    }

    fn owner(&self) -> Option<Owner<'_>> {
        Some(Owner::Run {
            job: self.job,
            offered: self.offered,
        })
    }
}

/// A shared guest handle, so one connection backs the session.
pub struct Shared(pub Arc<dyn Guest>);

#[async_trait]
impl Guest for Shared {
    fn limits(&self) -> GuestLimits {
        self.0.limits()
    }

    async fn start(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<Box<dyn GuestRun>, ClientError> {
        self.0.start(op, rerun_of, command).await
    }

    async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        self.0.cancel(op).await
    }

    async fn start_detached(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<bool, ClientError> {
        self.0.start_detached(op, rerun_of, command).await
    }

    async fn poll(
        &self,
        op: OperationId,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, ClientError> {
        self.0
            .poll(op, stdout_offset, stderr_offset, max_bytes)
            .await
    }
}

/// An open sandbox.
///
/// The file tools work through `session`. The shell tools also keep their
/// commands in `processes`, which [`Sandboxes::stop`] and
/// [`Sandboxes::finish`] close before the VM stops.
pub struct Open {
    pub target: Target,
    pub binding: Option<Arc<seed::Binding>>,
    repository: Option<Arc<Repository>>,
    /// Operations in the guest, one at a time, each checked by the gate.
    pub session: Session<Shared>,
    /// Commands `shell` started, with their process IDs.
    pub processes: Processes,
    /// Runtimes in the image, as its manifest lists them.
    pub runtimes: BTreeMap<String, String>,
    pub provisioned: super::toolset::Inventory,
    pub outbound: bool,
    pub downloads: Arc<AtomicU64>,
    vm: String,
    disk: Uuid,
}

impl Open {
    /// The attempt's disk handle. Every start gets a new one.
    pub fn disk(&self) -> Uuid {
        self.disk
    }
}

/// Why a tool could not reach the attempt's sandbox. Fixed words.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// `sandbox_start` was not called in this attempt.
    NotStarted,
    /// `sandbox_stop` already stopped it.
    Stopped,
}

impl Unavailable {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Stopped => "stopped",
        }
    }

    /// A tool result for the model.
    pub fn to_json(self) -> Value {
        json!({"status": "refused", "reason": self.reason(), "hint": hint(self.reason())})
    }
}

/// What a `sandbox_start` call came to.
pub enum StartOutcome {
    Started {
        open: Arc<Open>,
        already: bool,
    },
    /// Refused by its arguments, its state or policy, with a fixed reason.
    Refused(&'static str),
    /// Allowed, but no VM could be started. Nothing was kept.
    Failed,
}

impl StartOutcome {
    /// The tool result. It names the mode, the working directory, the shell
    /// and the runtimes, and never a VM ID, a disk, a host path or an error.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Started { open, already } => {
                let mut value = json!({
                    "status": "started",
                    "already_started": already,
                    "workspace": match &open.binding {
                        Some(binding) => json!({"mode": "repository", "repository": binding.target.repository,
                            "provider": binding.target.provider, "revision": binding.commit}),
                        None => json!({"mode": "scratch"}),
                    },
                    "cwd": GUEST_WORKSPACE,
                    "shell": SHELL,
                    "utilities": open.runtimes,
                    "provisioned": {
                        "runtimes": open.provisioned.runtimes,
                        "missing": open.provisioned.missing,
                        "npm": open.provisioned.npm.as_ref().map(|npm| json!({
                            "packages": npm.packages,
                            "missing": npm.missing.len(),
                            "refused": npm.refused,
                        })),
                    },
                    "offline": !open.outbound,
                    "network": if open.outbound { "https_proxy" } else { "offline" },
                });
                if let Some(binding) = &open.binding
                    && !binding.guidance.is_empty()
                {
                    value["repository_guidance"] = binding.guidance.to_json();
                }
                value
            }
            Self::Refused(reason) => {
                json!({"status": "refused", "reason": reason, "hint": hint(reason)})
            }
            Self::Failed => json!({
                "status": "failed",
                "reason": "start_failed",
                "hint": hint("start_failed"),
            }),
        }
    }
}

/// What a `sandbox_stop` call came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopOutcome {
    Stopped,
    AlreadyStopped,
    NotStarted,
    /// The supervisor could not confirm the VM is gone. No tool can use it,
    /// and the stop is tried again when the run finishes.
    Failed,
}

impl StopOutcome {
    pub fn to_json(self) -> Value {
        match self {
            Self::Stopped => json!({"status": "stopped"}),
            Self::AlreadyStopped => json!({"status": "already_stopped"}),
            Self::NotStarted => json!({"status": "not_started"}),
            Self::Failed => json!({"status": "stop_failed", "hint": hint("stop_failed")}),
        }
    }
}

/// A short instruction for each fixed reason.
fn hint(reason: &str) -> &'static str {
    match reason {
        "repository_unavailable"
        | "malformed_repository"
        | "repository_metadata"
        | "invalid_revision" => {
            "Name an approved repository as owner/name. Optional revision must be a full commit SHA."
        }
        "vm_selection" => {
            "The host picks the sandbox for this request. Call sandbox_start with no arguments."
        }
        "unknown_argument" | "invalid_arguments" => {
            "Use no arguments for scratch, or pass tools with node, bun or rust version strings."
        }
        "target_change" => "Call sandbox_stop first, then sandbox_start with the other repository.",
        "not_started" => "Call sandbox_start first.",
        "stopped" => "This sandbox stopped. Call sandbox_start to open a new one.",
        "start_failed" => {
            "The sandbox could not start. Say so and continue without it; do not claim anything ran."
        }
        "stop_failed" => {
            "The workspace can no longer be used. Hoot stops it again when this request ends."
        }
        "no_saved_workspace" => {
            "No saved scratch files are available for this requester in this thread. Use sandbox_start for new work."
        }
        "workspace_unavailable" => {
            "Saved workspace unavailable. No replacement was created. Resume needs the original host, image and current access. Ask before resetting shared files."
        }
        "unavailable" => "Sandboxes are not available on this host. Continue without one.",
        IMPLEMENTER_HOLDS => {
            "A background Implementer job in this thread is using the thread's sandbox, and a thread has one sandbox at a time. Continue without a sandbox. The job's status, steer and stop tools still work."
        }
        THREAD_BUSY => {
            "Another sandbox in this thread is still running, and a thread has one sandbox at a time. Say so and continue without one; do not claim anything ran. The user can ask again once it has stopped."
        }
        "sandbox_off" => "The sandbox is turned off for this channel. Continue without it.",
        _ => "The sandbox is not available for this request. Continue without it.",
    }
}

/// Fields that pick a VM, a disk or a host. The host picks the sandbox.
const VM_FIELDS: &[&str] = &[
    "disk",
    "host",
    "id",
    "instance",
    "machine",
    "sandbox",
    "sandbox_id",
    "vm",
    "vm_id",
    "vm_name",
    "workspace",
    "workspace_id",
];

/// Fields that describe a repository. Without `repository` they are
/// refused, never ignored.
const REPOSITORY_FIELDS: &[&str] = &[
    "branch",
    "clone_url",
    "commit",
    "owner",
    "path",
    "pin",
    "provider",
    "ref",
    "repo",
    "revision",
    "sha",
    "subdirectory",
    "tag",
    "token",
    "url",
];

/// Reads `sandbox_start` arguments. No arguments, or `{}`, is scratch.
pub fn parse(args: &Value) -> Result<Target, &'static str> {
    arguments(args).map(|a| a.target)
}

struct Arguments {
    target: Target,
    repository: Option<RepositoryArgs>,
    tools: Vec<(String, String)>,
}

fn arguments(args: &Value) -> Result<Arguments, &'static str> {
    let mut scratch = Arguments {
        target: Target::Scratch,
        repository: None,
        tools: Vec::new(),
    };
    let fields = match args {
        Value::Null => return Ok(scratch),
        Value::Object(fields) => fields,
        _ => return Err("invalid_arguments"),
    };
    if fields.keys().any(|key| VM_FIELDS.contains(&key.as_str())) {
        return Err("vm_selection");
    }
    if fields.contains_key("repository") {
        let repo: RepositoryArgs =
            serde_json::from_value(args.clone()).map_err(|_| "malformed_repository")?;
        if !crate::repositories::valid_target(&repo.repository, repo.provider.as_deref()) {
            return Err("malformed_repository");
        }
        if repo
            .revision
            .as_deref()
            .is_some_and(|sha| !seed::valid_revision(sha))
        {
            return Err("invalid_revision");
        }
        return Ok(Arguments {
            target: Target::Repository,
            repository: Some(repo),
            tools: Vec::new(),
        });
    }
    if fields
        .keys()
        .any(|key| REPOSITORY_FIELDS.contains(&key.as_str()))
    {
        return Err("repository_metadata");
    }
    if fields.keys().any(|key| key != "tools") {
        return Err("unknown_argument");
    }
    if let Some(tools) = fields.get("tools") {
        for (name, value) in tools.as_object().ok_or("invalid_arguments")? {
            let version = value.as_str().ok_or("invalid_arguments")?;
            if super::runtimes::Tool::from_name(name).is_none() || version.len() > 64 {
                return Err("invalid_arguments");
            }
            scratch.tools.push((name.clone(), version.to_owned()));
        }
    }
    Ok(scratch)
}

#[derive(Default)]
enum State {
    #[default]
    Empty,
    Open(Arc<Open>),
    Stopped,
    /// Stopped. `pending` holds a VM whose stop failed, to try again.
    Closed {
        pending: Option<String>,
    },
}

type Slot = Arc<tokio::sync::Mutex<State>>;

/// The thread a job belongs to, as the supervisor is told.
#[derive(Clone, Copy)]
pub struct Thread<'a> {
    pub channel: &'a str,
    pub root: &'a str,
}

/// This worker's open sandboxes, one per claimed attempt.
#[derive(Default)]
pub struct Sandboxes {
    backend: OnceLock<Arc<dyn Lifecycle>>,
    runs: Mutex<HashMap<Key, Slot>>,
}

impl Sandboxes {
    /// A table with a supervisor already installed.
    pub fn with(backend: Arc<dyn Lifecycle>) -> Self {
        let sandboxes = Self::default();
        let _ = sandboxes.backend.set(backend);
        sandboxes
    }

    /// Install the supervisor once this host passed every readiness check
    /// ([`super::readiness::check`]). Returns false if one is installed.
    pub fn install(&self, backend: Arc<dyn Lifecycle>) -> bool {
        self.backend.set(backend).is_ok()
    }

    /// Whether this host can start sandboxes at all.
    pub fn available(&self) -> bool {
        self.backend.get().is_some()
    }

    fn slot(&self, key: Key) -> Slot {
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .clone()
    }

    fn existing(&self, key: Key) -> Option<Slot> {
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    }

    /// Only a live chat policy can request a resume. No disk, VM,
    /// requester or thread identifier comes from the model.
    pub(crate) async fn resume(&self, policy: &JobPolicy<'_>) -> StartOutcome {
        let job = policy.job;
        self.open_workspace(
            policy,
            Key::of(job),
            Thread {
                channel: &job.channel,
                root: &job.root,
            },
            &json!({}),
            true,
        )
        .await
    }

    /// Handle `sandbox_start` for the attempt `key` of a job in `thread`.
    pub async fn start(
        &self,
        policy: &dyn Policy,
        key: Key,
        thread: Thread<'_>,
        args: &Value,
    ) -> StartOutcome {
        self.open_workspace(policy, key, thread, args, false).await
    }

    async fn open_workspace(
        &self,
        policy: &dyn Policy,
        key: Key,
        thread: Thread<'_>,
        args: &Value,
        require_saved: bool,
    ) -> StartOutcome {
        let Arguments {
            target: requested,
            repository,
            tools,
        } = match arguments(args) {
            Ok(target) => target,
            Err(reason @ ("malformed_repository" | "repository_metadata" | "invalid_revision")) => {
                // Audited as a repository request. A denial for the lease,
                // a pause or the audience says so; otherwise the argument's
                // own reason does.
                let decision = policy.open(Mode::Repository).await;
                return StartOutcome::Refused(match decision.reason {
                    "repository_unavailable" => reason,
                    other => other,
                });
            }
            Err(reason) => return StartOutcome::Refused(reason),
        };
        let slot = self.slot(key);
        let mut state = slot.lock().await;
        match &*state {
            State::Closed { .. } => return StartOutcome::Refused("stopped"),
            State::Open(open) if open.target != requested => {
                return StartOutcome::Refused("target_change");
            }
            State::Open(_) | State::Empty | State::Stopped => {}
        }
        // A name alone cannot authorize a repository. Live checks the sandbox
        // permission and binds the broker's target before it opens the VM.
        if requested == Target::Scratch || !self.backend.get().is_some_and(|b| b.repositories()) {
            let decision = policy.open(requested.mode()).await;
            if !decision.allowed {
                return StartOutcome::Refused(decision.reason);
            }
            if requested == Target::Repository {
                return StartOutcome::Refused("repository_unavailable");
            }
        }
        if let State::Open(open) = &*state {
            if let Some(repo) = &repository {
                let Some(bound) = &open.repository else {
                    return StartOutcome::Refused("repository_unavailable");
                };
                if bound
                    .binding
                    .follow_up(
                        Some(&repo.repository),
                        repo.provider.as_deref(),
                        repo.revision.as_deref(),
                    )
                    .is_err()
                {
                    return StartOutcome::Refused("target_change");
                }
                if !policy.allow(Action::Read).await.allowed || bound.check().await.is_err() {
                    return StartOutcome::Refused("repository_access_changed");
                }
            }
            return StartOutcome::Started {
                open: open.clone(),
                already: true,
            };
        }
        let Some(backend) = self.backend.get() else {
            return StartOutcome::Refused("unavailable");
        };
        let start = Start {
            run: key.run,
            token: key.token,
            channel: thread.channel.to_owned(),
            thread: thread.root.to_owned(),
            target: requested,
            require_saved,
            tools,
            repository,
            disk: Uuid::new_v4(),
        };
        match backend.start(&start, policy.owner()).await {
            Ok(started) => {
                let open = Arc::new(Open {
                    target: requested,
                    binding: started.repository.as_ref().map(|r| r.binding.clone()),
                    repository: started.repository,
                    session: Session::new(Shared(started.guest)),
                    processes: Processes::new(),
                    runtimes: started.runtimes,
                    provisioned: started.provisioned,
                    outbound: started.outbound,
                    downloads: started.downloads,
                    vm: started.vm,
                    disk: start.disk,
                });
                if open.outbound
                    && let Some(binding) = &open.binding
                    && crate::publish::hosted(&binding.target.provider)
                {
                    fetch_history(&open, policy, binding).await;
                }
                *state = State::Open(open.clone());
                StartOutcome::Started {
                    open,
                    already: false,
                }
            }
            Err(error) => match error.downcast_ref::<Refusal>() {
                Some(Refusal(reason)) => StartOutcome::Refused(reason),
                None => {
                    tracing::warn!(run = %key.run, error = %error, "sandbox start failed");
                    StartOutcome::Failed
                }
            },
        }
    }

    /// Verify while the lease is live. A preview or late instruction may
    /// continue using the shell, so only stop and finish close its processes.
    pub async fn seal(&self, key: Key) -> Result<verify::Sealed, &'static str> {
        let open = self.sandbox(key).await.map_err(Unavailable::reason)?;
        let repo = open
            .repository
            .as_ref()
            .ok_or(verify::Refusal::Scratch.reason())?;
        repo.seal(&open.session).await
    }

    /// The attempt's open sandbox, for the tools that work in it. The tools
    /// still ask the gate for every operation.
    pub async fn sandbox(&self, key: Key) -> Result<Arc<Open>, Unavailable> {
        let Some(slot) = self.existing(key) else {
            return Err(Unavailable::NotStarted);
        };
        match &*slot.lock().await {
            State::Open(open) => Ok(open.clone()),
            State::Empty => Err(Unavailable::NotStarted),
            State::Stopped | State::Closed { .. } => Err(Unavailable::Stopped),
        }
    }

    pub(crate) async fn preview(
        &self,
        job: &Job,
        id: &str,
        port: u16,
        revision: i64,
    ) -> anyhow::Result<String> {
        anyhow::ensure!(port >= 1024);
        let slot = self
            .existing(Key::of(job))
            .ok_or_else(|| anyhow::anyhow!("no sandbox"))?;
        let mut state = slot.lock().await;
        let State::Open(open) = &*state else {
            anyhow::bail!("closed")
        };
        let op = open
            .processes
            .running(&job.id.to_string(), id)
            .ok_or_else(|| anyhow::anyhow!("no process"))?;
        if let Some(repo) = &open.repository {
            repo.check()
                .await
                .map_err(|_| anyhow::anyhow!("access changed"))?;
        }
        let backend = self
            .backend
            .get()
            .ok_or_else(|| anyhow::anyhow!("unavailable"))?;
        let url = backend.preview(&open.vm, job, &op, port, revision).await?;
        *state = State::Closed { pending: None };
        Ok(url)
    }

    /// Handle `sandbox_stop`: stop the attempt's VM and discard its runtime.
    pub async fn stop(&self, key: Key) -> StopOutcome {
        let Some(slot) = self.existing(key) else {
            return StopOutcome::NotStarted;
        };
        let mut state = slot.lock().await;
        let open = match std::mem::replace(&mut *state, State::Closed { pending: None }) {
            State::Open(open) => open,
            State::Empty => {
                *state = State::Empty;
                return StopOutcome::NotStarted;
            }
            State::Stopped => {
                *state = State::Stopped;
                return StopOutcome::AlreadyStopped;
            }
            State::Closed { pending: None } => return StopOutcome::AlreadyStopped,
            State::Closed { pending: Some(vm) } => {
                return match self.halt(&vm).await {
                    true => StopOutcome::AlreadyStopped,
                    false => {
                        *state = State::Closed { pending: Some(vm) };
                        StopOutcome::Failed
                    }
                };
            }
        };
        open.processes.close_all(&open.session).await;
        if self.halt(&open.vm).await {
            *state = State::Stopped;
            StopOutcome::Stopped
        } else {
            *state = State::Closed {
                pending: Some(open.vm.clone()),
            };
            StopOutcome::Failed
        }
    }

    /// Stop and forget every sandbox of `run`, when an attempt of it ends:
    /// completed, cancelled, revoked or expired. Returns how many VMs it
    /// could not stop.
    pub async fn finish(&self, run: Uuid) -> usize {
        let slots: Vec<(Key, Slot)> = {
            let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<Key> = runs.keys().filter(|k| k.run == run).copied().collect();
            keys.into_iter()
                .filter_map(|k| runs.remove(&k).map(|slot| (k, slot)))
                .collect()
        };
        let mut failed = 0;
        for (key, slot) in slots {
            // Waits for a start in progress, so a VM it boots is stopped too.
            let mut state = slot.lock().await;
            let vm = match std::mem::replace(&mut *state, State::Closed { pending: None }) {
                State::Open(open) => {
                    open.processes.close_all(&open.session).await;
                    Some(open.vm.clone())
                }
                State::Closed { pending } => pending,
                State::Empty | State::Stopped => None,
            };
            if let Some(vm) = vm
                && !self.halt(&vm).await
            {
                tracing::warn!(run = %key.run, "sandbox stop failed when the run ended");
                failed += 1;
            }
        }
        failed
    }

    async fn halt(&self, vm: &str) -> bool {
        let Some(backend) = self.backend.get() else {
            return false;
        };
        match backend.stop(vm).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(error = %error, "sandbox stop failed");
                false
            }
        }
    }
}

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod tests;
