//! Ties a disposable VM to its owner: a chat run's lease or a background
//! Implementer job's lease, its sandbox authorization and its thread.
//!
//! A VM lives only while the run that opened it still holds the read token it
//! had at start and the sandbox policy still allows it. [`Session`] is that VM
//! as a worker sees it. A chat run's lease is its read lease in `queue_runs`
//! ([`Binding::new`]). An Implementer job's is its lease in
//! `implementer_jobs` while it is working, which also ends at the job's
//! deadline ([`Binding::implementer`]). Both get every rule below; only the
//! table that holds the lease differs ([`Lessee`]).
//!
//! - [`Binding`] names the owner: the run and its token, this host, the thread
//!   and the mode. It refuses combinations the policy never allows, such as
//!   repository fields on a scratch sandbox or an unattended run.
//! - [`Session::open`] asks [`policy::open`], then claims the thread in
//!   `sandbox_vms`. At most one VM per thread is not yet proven stopped,
//!   whoever owns it, so a second worker, or a chat turn while an Implementer
//!   job holds the thread's VM (and the other way round), gets
//!   [`Refused::Busy`] until the supervisor has proven the old guest gone.
//!   [`thread_holder`] says whose VM holds the thread. A VM whose stop could
//!   not be proven keeps the thread until [`recycle::keep`] has stopped it.
//! - [`Session::operate`] records the operation ID before it dispatches
//!   anything to the guest, runs it while a watchdog rechecks the lease and the
//!   policy, and seals the result only while the run still holds the same
//!   token. Output from a stale owner is discarded and the operation is
//!   interrupted. A repeated operation ID never dispatches again: a sealed
//!   result is returned as it was, and an interrupted one stays interrupted.
//! - Slack Stop, a lost lease, revoked access, a paused channel or Hoot, the
//!   local deadline or an unreadable database stops the VM. A session that is
//!   dropped, for example when the lease guard abandons the read, stops its VM
//!   in the background.
//! - [`reconcile`] runs when a worker starts, before it opens a session. It
//!   reaps every VM, reservation, socket and disk this host still holds and
//!   marks their dispatched operations interrupted.
//! - [`check_delivery`] runs from the delivery lease before the reply, files
//!   and visuals go out together. It rechecks the revisions recorded when the
//!   sandbox opened, so the expired read token is never needed.
//!
//! The VM process belongs to a [`Supervisor`]: [`Qemu`] for the QEMU
//! manager, which reconciles the host before it hands out the supervisor.
//! Saved disks stay on the owning host. A different host refuses resume.
use super::policy::{self, Action, Decision, Lessee, Mode};
use super::{recycle, volumes};
use crate::{App, Job, Stage};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// The largest result an operation may seal. Callers bound guest output first.
pub const RESULT_BYTES: usize = 256 * 1024;

/// Who owns a VM.
#[derive(Clone, Debug)]
pub struct Binding {
    pub run_id: Uuid,
    pub token: Uuid,
    pub host: String,
    pub team_id: String,
    pub generation: i64,
    pub channel: String,
    pub root: String,
    pub actor: String,
    pub scope_revision: i64,
    pub mode: Mode,
    /// The table that holds the owner's lease.
    pub lessee: Lessee,
    pub(super) repository: Option<super::seed::Target>,
    pub(super) volume: Option<volumes::Request>,
    deadline: chrono::DateTime<chrono::Utc>,
    pub(super) cancelled: Arc<AtomicBool>,
}

/// A claimed Implementer job's lease, as its worker holds it, with what the
/// job was admitted under.
#[derive(Clone)]
pub struct JobLease {
    /// The requesting chat job with its original grants for repository access.
    pub origin: Option<Box<Job>>,
    pub job: Uuid,
    pub token: Uuid,
    pub team_id: String,
    pub generation: i64,
    pub channel: String,
    pub root: String,
    /// The requester.
    pub actor: String,
    pub scope_revision: i64,
    /// The sandbox revision the job was offered the sandbox under.
    pub sandbox_revision: i64,
    pub deadline: chrono::DateTime<chrono::Utc>,
    /// Set once the job must stop, here or in another process.
    pub stopped: Arc<AtomicBool>,
}

/// A combination a sandbox never accepts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Invalid {
    /// Repository mode requires an authorized host binding.
    Repository,
    /// A scratch sandbox was given repository fields.
    RepositoryOnScratch,
    /// The run is not a claimed read.
    Stage,
    /// Scheduled and watch runs never open a sandbox.
    Unattended,
    /// The host, channel, thread or requester is missing or malformed, or the
    /// host is not the supervisor's.
    Identity,
}

impl Binding {
    /// The owner of a VM for a claimed read on `host`. `repository` is
    /// whatever repository field the caller was given, if any.
    pub fn new(
        job: &Job,
        host: &str,
        mode: Mode,
        repository: Option<&str>,
    ) -> Result<Self, Invalid> {
        match (mode, repository) {
            (Mode::Repository, _) => return Err(Invalid::Repository),
            (Mode::Scratch, Some(_)) => return Err(Invalid::RepositoryOnScratch),
            (Mode::Scratch, None) => {}
        }
        if job.stage != Stage::Read {
            return Err(Invalid::Stage);
        }
        if job.unattended() {
            return Err(Invalid::Unattended);
        }
        if !valid_host(host)
            || !job.channel.starts_with('C')
            || job.root.is_empty()
            || job.actor.is_empty()
        {
            return Err(Invalid::Identity);
        }
        Ok(Self {
            run_id: job.id,
            token: job.token,
            host: host.into(),
            team_id: job.team_id.clone(),
            generation: job.generation,
            channel: job.channel.clone(),
            root: job.root.clone(),
            actor: job.actor.clone(),
            scope_revision: job.scope_revision,
            mode,
            lessee: Lessee::Run,
            repository: None,
            volume: None,
            deadline: job.deadline,
            cancelled: job.paused.clone(),
        })
    }

    /// The owner of a VM for a claimed Implementer job on `host`, under the
    /// same rules as [`Binding::new`]. An Implementer job is always attended:
    /// its requester started it from a chat turn and can stop it.
    pub fn implementer(
        job: &JobLease,
        host: &str,
        mode: Mode,
        repository: Option<&str>,
    ) -> Result<Self, Invalid> {
        match (mode, repository) {
            (Mode::Repository, _) => return Err(Invalid::Repository),
            (Mode::Scratch, Some(_)) => return Err(Invalid::RepositoryOnScratch),
            (Mode::Scratch, None) => {}
        }
        if !valid_host(host)
            || !job.channel.starts_with('C')
            || job.root.is_empty()
            || job.actor.is_empty()
        {
            return Err(Invalid::Identity);
        }
        Ok(Self {
            run_id: job.job,
            token: job.token,
            host: host.into(),
            team_id: job.team_id.clone(),
            generation: job.generation,
            channel: job.channel.clone(),
            root: job.root.clone(),
            actor: job.actor.clone(),
            scope_revision: job.scope_revision,
            mode,
            lessee: Lessee::Implementer,
            repository: None,
            volume: None,
            deadline: job.deadline,
            cancelled: job.stopped.clone(),
        })
    }

    pub(super) fn request(&self, action: Action, offered: i64) -> policy::Request<'_> {
        policy::Request {
            team_id: &self.team_id,
            generation: self.generation,
            channel: &self.channel,
            root: &self.root,
            actor: &self.actor,
            run_id: self.run_id,
            token: self.token,
            scope_revision: self.scope_revision,
            action,
            mode: self.mode,
            repository: self.repository.as_ref(),
            offered,
        }
    }
}

/// One fixed SQL statement for each lessee: `$before`, then the rows of the
/// lessee's table that hold their lease now (as `id`, `token`, `team_id`,
/// `generation`, `channel` and `root`), then `$after`. A chat run holds its
/// read lease in `queue_runs`; an Implementer job holds its lease in
/// `implementer_jobs` while it is working, and never past its deadline.
macro_rules! leased {
    ($lessee:expr, $before:literal, $after:literal) => {
        match $lessee {
            Lessee::Run => concat!(
                $before,
                "(SELECT id, token, team_id, generation, channel, root FROM queue_runs
                  WHERE stage='read' AND lease_until > clock_timestamp()
                    AND expires_at > clock_timestamp())",
                $after
            ),
            Lessee::Implementer => concat!(
                $before,
                "(SELECT id, token, team_id, generation, channel, root FROM implementer_jobs
                  WHERE state IN ('working','blocked') AND lease_until > clock_timestamp()
                    AND deadline > clock_timestamp())",
                $after
            ),
        }
    };
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 64
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The stable name this host records its VMs under: `HOOT_INSTANCE` if set,
/// otherwise the host name. Unlike the log instance it has no process ID, so
/// a restarted worker finds what its predecessor left. Each Hoot process on
/// one machine needs its own `HOOT_INSTANCE`.
pub fn this_host() -> String {
    let explicit = std::env::var(crate::telemetry::INSTANCE_ENV).ok();
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok());
    [explicit, host]
        .into_iter()
        .flatten()
        .map(|name| {
            name.trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                .take(64)
                .collect::<String>()
        })
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "hoot".into())
}

/// What a VM is started for. The supervisor names the VM's private resources
/// by `vm`, so [`Supervisor::held`] can report them after a restart.
#[derive(Clone, Debug)]
pub struct Spec {
    pub vm: Uuid,
    pub run: Uuid,
    pub mode: Mode,
    runtimes: Option<std::path::PathBuf>,
    outbound: bool,
    volume: Option<volumes::Request>,
}

/// The calls this module needs from the VM supervisor.
#[async_trait]
pub trait Supervisor: Send + Sync + 'static {
    type Vm: Send + Sync + 'static;

    /// The stable name of this host, as [`this_host`] gives it.
    fn host(&self) -> &str;

    /// Reserve capacity, boot and wait for the guest daemon. The supervisor
    /// bounds the boot. On error nothing of the VM remains.
    async fn start(&self, spec: &Spec) -> anyhow::Result<Self::Vm>;

    /// Stop the guest, force it if it does not stop in time, release its
    /// reservation and delete its disposable resources. `Ok` proves the guest
    /// is gone.
    async fn stop(&self, vm: Self::Vm) -> anyhow::Result<()>;

    /// Every VM this host still holds anything for: a process, a reservation,
    /// a socket or a disk.
    async fn held(&self) -> anyhow::Result<Vec<Uuid>>;

    /// Stop and delete whatever this host holds for `vm`. `Ok` proves it is
    /// gone, also when nothing was held.
    async fn reap(&self, vm: Uuid) -> anyhow::Result<()>;

    /// What `vm` uses now, or `None` when this host cannot tell.
    fn measure(&self, _vm: Uuid) -> Option<super::stats::Measured> {
        None
    }
}

/// How often a running operation is rechecked, and the longest a VM lives.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub tick: Duration,
    pub lifetime: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(2),
            lifetime: Duration::from_secs(2 * 60 * 60),
        }
    }
}

/// Why a VM stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ended {
    /// The worker finished with it.
    Closed,
    /// The run was stopped or paused locally.
    Cancelled,
    /// The local deadline passed.
    Deadline,
    /// The policy denied: a [`Decision`] reason such as `lease`, `paused`,
    /// `sandbox_off`, `stale_sandbox` or `unavailable`.
    Denied(&'static str),
}

/// Why a VM was not opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refused {
    Invalid(Invalid),
    Denied(&'static str),
    /// Another VM for this thread is not yet proven stopped.
    Busy,
    /// The supervisor could not boot the guest.
    Boot,
}

/// What an operation may do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Exec,
    Edit,
    Poll,
}

impl Kind {
    fn action(self) -> Action {
        match self {
            Self::Exec => Action::Exec,
            Self::Edit => Action::Edit,
            Self::Poll => Action::Poll,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Exec => "exec",
            Self::Edit => "edit",
            Self::Poll => "poll",
        }
    }
}

/// The result of one operation ID.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Dispatched now and sealed.
    Done(serde_json::Value),
    /// Sealed earlier. Returned again, never dispatched again.
    Sealed(serde_json::Value),
    /// Dispatched earlier with an uncertain outcome. Never dispatched again.
    Interrupted,
}

#[derive(Debug)]
pub enum OpError {
    /// The VM stopped. Nothing more runs in it.
    Ended(Ended),
    /// The operation ID belongs to another run.
    Conflict,
    /// The guest call failed. The operation is interrupted.
    Failed(anyhow::Error),
}

/// One run's VM.
pub struct Session<S: Supervisor> {
    app: App,
    supervisor: Arc<S>,
    binding: Binding,
    vm_id: Uuid,
    vm: Option<S::Vm>,
    pub(super) deadline: Instant,
    timing: Timing,
    ended: Option<Ended>,
    /// A watchdog may finish teardown before the worker calls close.
    /// A consumed VM handle alone does not prove that it stopped.
    stop_recorded: bool,
    pub(super) tunnels: tokio::task::JoinSet<()>,
    /// Hands the VM to [`recycle::keep`] if this session cannot stop it.
    owned: Option<recycle::Owned>,
    pub(super) provisioned: super::provision::Prepared,
}

impl<S: Supervisor> Session<S> {
    /// Open a VM for the run in `binding`, offered the sandbox under sandbox
    /// revision `offered`.
    pub async fn open(
        app: &App,
        supervisor: Arc<S>,
        binding: Binding,
        offered: i64,
        timing: Timing,
    ) -> Result<Self, Refused> {
        Self::open_with(app, supervisor, binding, offered, timing, None).await
    }

    pub(super) async fn open_with(
        app: &App,
        supervisor: Arc<S>,
        binding: Binding,
        offered: i64,
        timing: Timing,
        request: Option<super::provision::Request<'_>>,
    ) -> Result<Self, Refused> {
        if binding.host != supervisor.host() {
            return Err(Refused::Invalid(Invalid::Identity));
        }
        let left = (binding.deadline - chrono::Utc::now())
            .to_std()
            .unwrap_or_default();
        let deadline = Instant::now() + left.min(timing.lifetime);
        let decision =
            policy::check_for(app, binding.lessee, &binding.request(Action::Open, offered)).await;
        if !decision.allowed {
            return Err(Refused::Denied(decision.reason));
        }
        let provisioned = match request {
            Some(request) => tokio::time::timeout_at(deadline, request.prepare(app, &binding))
                .await
                .map_err(|_| Refused::Boot)??,
            None => Default::default(),
        };
        let outbound = policy::outbound_enabled(app, &binding.channel, offered)
            .await
            .unwrap_or(false);
        let vm_id = Uuid::new_v4();
        // Listed before the row exists, so a start that is dropped at any
        // point still has its row and guest cleaned up.
        let owned = app.vms.own(vm_id, deadline);
        match claim(app, &binding, vm_id).await {
            Ok(true) => {}
            Ok(false) => {
                owned.stopped();
                return Err(match lease_held(app, &binding).await {
                    Ok(true) => Refused::Busy,
                    Ok(false) => Refused::Denied("lease"),
                    Err(_) => Refused::Denied("unavailable"),
                });
            }
            Err(_) => return Err(Refused::Denied("unavailable")),
        }
        let spec = Spec {
            vm: vm_id,
            run: binding.run_id,
            mode: binding.mode,
            volume: binding.volume,
            outbound,
            runtimes: provisioned
                .disk
                .as_ref()
                .map(|disk| disk.image().to_owned()),
        };
        let vm = match tokio::time::timeout_at(deadline, supervisor.start(&spec)).await {
            Ok(Ok(vm)) => vm,
            _ => {
                if supervisor.reap(vm_id).await.is_ok() && mark_stopped(app, vm_id).await.is_ok() {
                    owned.stopped();
                }
                return Err(Refused::Boot);
            }
        };
        let mut session = Self {
            app: app.clone(),
            supervisor,
            binding,
            vm_id,
            vm: Some(vm),
            deadline,
            timing,
            ended: None,
            stop_recorded: false,
            owned: Some(owned),
            provisioned,
            tunnels: tokio::task::JoinSet::new(),
        };
        let running = sqlx::query(leased!(
            session.binding.lessee,
            "UPDATE sandbox_vms v SET state='running' FROM ",
            " r WHERE v.vm_id=$1 AND v.state='starting' AND r.id=v.run_id AND r.token=v.token"
        ))
        .bind(vm_id)
        .execute(&app.db)
        .await;
        match running {
            Ok(r) if r.rows_affected() == 1 => {
                if session.binding.volume.is_some()
                    && (!volumes::ready(&app.db, vm_id).await || session.check().await.is_err())
                {
                    session.end(Ended::Denied("workspace_unavailable")).await;
                    return Err(Refused::Denied("workspace_unavailable"));
                }
                Ok(session)
            }
            Ok(_) => {
                session.end(Ended::Denied("lease")).await;
                Err(Refused::Denied("lease"))
            }
            Err(_) => {
                session.end(Ended::Denied("unavailable")).await;
                Err(Refused::Denied("unavailable"))
            }
        }
    }

    /// The VM's ID, as recorded in `sandbox_vms`.
    pub fn id(&self) -> Uuid {
        self.vm_id
    }

    /// The running VM, until it stops. For callers that check the lease
    /// themselves with [`Session::check`] before each use.
    pub fn vm(&self) -> Option<&S::Vm> {
        if self.ended.is_some() {
            return None;
        }
        self.vm.as_ref()
    }

    /// Why the VM stopped, once it has.
    pub fn ended(&self) -> Option<Ended> {
        self.ended
    }

    /// Recheck the lease and the policy now, and stop the VM if either no
    /// longer holds. For callers between operations.
    pub async fn check(&mut self) -> Result<(), Ended> {
        self.check_for(false).await
    }

    pub(super) async fn check_for(&mut self, activity: bool) -> Result<(), Ended> {
        if let Some(ended) = self.ended {
            return Err(ended);
        }
        match self.watch(activity).await {
            Some(ended) => {
                self.end(ended).await;
                Err(ended)
            }
            None => Ok(()),
        }
    }

    async fn touch(&mut self) -> Result<(), Ended> {
        if self.binding.volume.is_some() && !volumes::current(&self.app.db, self.vm_id, true).await
        {
            let reason = Ended::Denied("workspace_unavailable");
            self.end(reason).await;
            return Err(reason);
        }
        Ok(())
    }

    /// Run operation `op` in the VM once. `run` gets the VM and returns the
    /// bounded result. It is called only if `op` was never dispatched before,
    /// after the operation is recorded, and its result counts only while the
    /// run still owns the VM.
    pub async fn operate<F>(&mut self, op: Uuid, kind: Kind, run: F) -> Result<Outcome, OpError>
    where
        F: for<'a> FnOnce(&'a S::Vm) -> BoxFuture<'a, anyhow::Result<serde_json::Value>>,
    {
        if let Some(ended) = self.ended {
            return Err(OpError::Ended(ended));
        }
        if let Some(ended) = self.local_end() {
            self.end(ended).await;
            return Err(OpError::Ended(ended));
        }
        let decision = policy::check_for(
            &self.app,
            self.binding.lessee,
            &self.binding.request(kind.action(), 0),
        )
        .await;
        if !decision.allowed {
            let ended = Ended::Denied(decision.reason);
            self.end(ended).await;
            return Err(OpError::Ended(ended));
        }
        self.touch().await.map_err(OpError::Ended)?;
        match self.record(op, kind).await {
            Ok(Recorded::New) => {}
            Ok(Recorded::Sealed(value)) => return Ok(Outcome::Sealed(value)),
            Ok(Recorded::Interrupted) => return Ok(Outcome::Interrupted),
            Ok(Recorded::Foreign) => return Err(OpError::Conflict),
            Ok(Recorded::NotOwner) => {
                let ended = Ended::Denied("lease");
                self.end(ended).await;
                return Err(OpError::Ended(ended));
            }
            Err(_) => {
                let ended = Ended::Denied("unavailable");
                self.end(ended).await;
                return Err(OpError::Ended(ended));
            }
        }
        let finished = {
            let vm = self.vm.as_ref().expect("an open session holds its VM");
            let work = run(vm);
            tokio::pin!(work);
            loop {
                let next = (Instant::now() + self.timing.tick).min(self.deadline);
                tokio::select! {
                    biased;
                    result = &mut work => break Ok(result),
                    _ = tokio::time::sleep_until(next) => {
                        if let Some(ended) = self.watch(false).await {
                            break Err(ended);
                        }
                    }
                }
            }
        };
        let value = match finished {
            Err(ended) => {
                let _ = interrupt(&self.app, op).await;
                self.end(ended).await;
                return Err(OpError::Ended(ended));
            }
            Ok(Err(e)) => {
                let _ = interrupt(&self.app, op).await;
                return Err(OpError::Failed(e));
            }
            Ok(Ok(value)) => value,
        };
        if value.to_string().len() > RESULT_BYTES {
            let _ = interrupt(&self.app, op).await;
            return Err(OpError::Failed(anyhow::anyhow!("sandbox result too large")));
        }
        let sealed = sqlx::query(leased!(
            self.binding.lessee,
            "UPDATE sandbox_operations o SET state='sealed', result=$2,
                finished_at=clock_timestamp()
             FROM sandbox_vms v, ",
            " r WHERE o.op_id=$1 AND o.state='dispatched' AND v.vm_id=o.vm_id
               AND v.state='running' AND r.id=v.run_id AND r.token=v.token"
        ))
        .bind(op)
        .bind(&value)
        .execute(&self.app.db)
        .await;
        match sealed {
            Ok(r) if r.rows_affected() == 1 => Ok(Outcome::Done(value)),
            other => {
                // Output from an owner that lost the run is never used.
                let _ = interrupt(&self.app, op).await;
                let ended = Ended::Denied(if other.is_ok() {
                    "lease"
                } else {
                    "unavailable"
                });
                self.end(ended).await;
                Err(OpError::Ended(ended))
            }
        }
    }

    /// Stop the VM. `true` once the supervisor proved the guest gone and the
    /// stop is recorded.
    pub async fn close(mut self) -> bool {
        self.end(Ended::Closed).await
    }

    fn local_end(&self) -> Option<Ended> {
        if self.binding.cancelled.load(Ordering::Acquire) {
            Some(Ended::Cancelled)
        } else if Instant::now() >= self.deadline {
            Some(Ended::Deadline)
        } else {
            None
        }
    }

    async fn watch(&self, activity: bool) -> Option<Ended> {
        if let Some(ended) = self.local_end() {
            return Some(ended);
        }
        let Decision { allowed, reason } = policy::peek_for(
            &self.app,
            self.binding.lessee,
            &self.binding.request(Action::Poll, 0),
        )
        .await;
        if allowed
            && self.binding.volume.is_some()
            && !volumes::current(&self.app.db, self.vm_id, activity).await
        {
            return Some(Ended::Denied("workspace_unavailable"));
        }
        (!allowed).then_some(Ended::Denied(reason))
    }

    pub(super) fn extend(&mut self, deadline: Instant) {
        self.deadline = deadline;
        if let Some(owned) = &self.owned {
            owned.extend(deadline);
        }
    }

    pub(super) async fn end(&mut self, ended: Ended) -> bool {
        self.ended.get_or_insert(ended);
        self.tunnels.shutdown().await;
        if let Some(vm) = self.vm.take() {
            self.stop_recorded = stop(&self.app, &*self.supervisor, self.vm_id, vm).await;
            // Dropped with this session if the stop above is cancelled.
            if let Some(owned) = self.owned.take()
                && self.stop_recorded
            {
                owned.stopped();
            }
        }
        self.stop_recorded
    }

    async fn record(&self, op: Uuid, kind: Kind) -> sqlx::Result<Recorded> {
        let earlier: Option<(Uuid, String, Option<serde_json::Value>)> =
            sqlx::query_as("SELECT run_id, state, result FROM sandbox_operations WHERE op_id=$1")
                .bind(op)
                .fetch_optional(&self.app.db)
                .await?;
        if let Some(earlier) = earlier {
            return Ok(recorded(self.binding.run_id, earlier));
        }
        let inserted = sqlx::query(leased!(
            self.binding.lessee,
            "INSERT INTO sandbox_operations(op_id,vm_id,run_id,kind,state)
             SELECT $1, v.vm_id, v.run_id, $3, 'dispatched'
             FROM sandbox_vms v JOIN ",
            " r ON r.id=v.run_id
             WHERE v.vm_id=$2 AND v.state='running' AND r.token=v.token
             ON CONFLICT (op_id) DO NOTHING"
        ))
        .bind(op)
        .bind(self.vm_id)
        .bind(kind.as_str())
        .execute(&self.app.db)
        .await?;
        if inserted.rows_affected() == 1 {
            return Ok(Recorded::New);
        }
        // A concurrent call may have recorded the same ID first.
        let earlier: Option<(Uuid, String, Option<serde_json::Value>)> =
            sqlx::query_as("SELECT run_id, state, result FROM sandbox_operations WHERE op_id=$1")
                .bind(op)
                .fetch_optional(&self.app.db)
                .await?;
        Ok(earlier.map_or(Recorded::NotOwner, |e| recorded(self.binding.run_id, e)))
    }
}

impl<S: Supervisor> Drop for Session<S> {
    fn drop(&mut self) {
        let Some(vm) = self.vm.take() else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (app, supervisor, id) = (self.app.clone(), self.supervisor.clone(), self.vm_id);
        let owned = self.owned.take();
        runtime.spawn(async move {
            if stop(&app, &*supervisor, id, vm).await
                && let Some(owned) = owned
            {
                owned.stopped();
            }
        });
    }
}

enum Recorded {
    New,
    Sealed(serde_json::Value),
    Interrupted,
    Foreign,
    NotOwner,
}

fn recorded(
    run: Uuid,
    (owner, state, result): (Uuid, String, Option<serde_json::Value>),
) -> Recorded {
    match (owner == run, state.as_str(), result) {
        (false, _, _) => Recorded::Foreign,
        (true, "sealed", Some(value)) => Recorded::Sealed(value),
        _ => Recorded::Interrupted,
    }
}

/// Claim the thread for a new VM, while the owner still holds its lease.
/// `false` when the lease is gone or another VM still holds the thread.
async fn claim(app: &App, binding: &Binding, vm_id: Uuid) -> sqlx::Result<bool> {
    let inserted = sqlx::query(leased!(
        binding.lessee,
        "INSERT INTO sandbox_vms(vm_id,run_id,token,host,team_id,generation,channel,root,mode,state)
         SELECT $1, r.id, r.token, $4, r.team_id, r.generation, r.channel, r.root, $5, 'starting'
         FROM ",
        " r WHERE r.id=$2 AND r.token=$3
           AND (r.team_id,r.generation,r.channel,r.root)=($6,$7,$8,$9)
         ON CONFLICT DO NOTHING"
    ))
    .bind(vm_id)
    .bind(binding.run_id)
    .bind(binding.token)
    .bind(&binding.host)
    .bind(binding.mode.as_str())
    .bind(&binding.team_id)
    .bind(binding.generation)
    .bind(&binding.channel)
    .bind(&binding.root)
    .execute(&app.db)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

async fn lease_held(app: &App, binding: &Binding) -> sqlx::Result<bool> {
    sqlx::query_scalar(leased!(
        binding.lessee,
        "SELECT EXISTS(SELECT 1 FROM ",
        " r WHERE r.id=$1 AND r.token=$2)"
    ))
    .bind(binding.run_id)
    .bind(binding.token)
    .fetch_one(&app.db)
    .await
}

/// Whose VM holds `binding`'s thread now, if any VM there is not yet proven
/// stopped: an Implementer job's, or else a chat run's. Reads PostgreSQL
/// only and changes nothing.
pub async fn thread_holder(app: &App, binding: &Binding) -> sqlx::Result<Option<Lessee>> {
    let implementer: Option<bool> = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM implementer_jobs j WHERE j.id=v.run_id)
         FROM sandbox_vms v
         WHERE (v.team_id,v.generation,v.channel,v.root)=($1,$2,$3,$4) AND v.state<>'stopped'
         LIMIT 1",
    )
    .bind(&binding.team_id)
    .bind(binding.generation)
    .bind(&binding.channel)
    .bind(&binding.root)
    .fetch_optional(&app.db)
    .await?;
    Ok(implementer.map(|implementer| {
        if implementer {
            Lessee::Implementer
        } else {
            Lessee::Run
        }
    }))
}

/// Whether any VM of this thread is not yet proven stopped. Reads
/// PostgreSQL only, for a worker that waits for the thread's sandbox.
pub async fn thread_held(
    app: &App,
    team: &str,
    generation: i64,
    channel: &str,
    root: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sandbox_vms
         WHERE (team_id,generation,channel,root)=($1,$2,$3,$4) AND state<>'stopped')",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(root)
    .fetch_one(&app.db)
    .await
}

/// Mark an operation whose outcome is uncertain. It is never dispatched again.
async fn interrupt(app: &App, op: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE sandbox_operations SET state='interrupted', finished_at=clock_timestamp()
         WHERE op_id=$1 AND state='dispatched'",
    )
    .bind(op)
    .execute(&app.db)
    .await?;
    Ok(())
}

/// The supervisor proved the guest gone: free the thread and interrupt what
/// was still dispatched.
pub(super) async fn mark_stopped(app: &App, vm_id: Uuid) -> sqlx::Result<()> {
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "UPDATE sandbox_operations SET state='interrupted', finished_at=clock_timestamp()
         WHERE vm_id=$1 AND state='dispatched'",
    )
    .bind(vm_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE sandbox_vms SET state='stopped', stopped_at=clock_timestamp()
         WHERE vm_id=$1 AND state<>'stopped'",
    )
    .bind(vm_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Stop a VM. The thread is freed only once the supervisor proves the guest
/// gone; until then the row says `stopping` and [`recycle::keep`] tries again.
async fn stop<S: Supervisor>(app: &App, supervisor: &S, vm_id: Uuid, vm: S::Vm) -> bool {
    let _ = sqlx::query(
        "UPDATE sandbox_vms SET state='stopping' WHERE vm_id=$1 AND state IN ('starting','running')",
    )
    .bind(vm_id)
    .execute(&app.db)
    .await;
    if let Err(e) = supervisor.stop(vm).await {
        tracing::warn!(event = "sandbox.stop", outcome = "unproven", vm = %vm_id, error = %e, "sandbox stop not proven; the thread stays held until it is recycled");
        return false;
    }
    match mark_stopped(app, vm_id).await {
        Ok(()) => true,
        Err(_) => {
            tracing::warn!(event = "sandbox.stop", outcome = "unrecorded", vm = %vm_id, "sandbox stopped but not recorded; trying again");
            false
        }
    }
}

/// The QEMU supervisor as this module uses it. Each VM's runtime directory
/// and cgroup are named after its row in `sandbox_vms`.
pub struct Qemu {
    store: Option<volumes::Store>,
    manager: Arc<super::manager::Manager>,
    host: String,
}

impl Qemu {
    pub(super) fn saves_files(&self) -> bool {
        self.store
            .as_ref()
            .is_some_and(|store| store.size > 0 && store.budget >= store.size)
    }

    /// The supervisor for `manager` on this host, after [`reconcile`] has
    /// reaped what an earlier process left. This is the only way to get one,
    /// so no session opens before the host is clean.
    pub async fn start(
        app: &App,
        manager: Arc<super::manager::Manager>,
    ) -> anyhow::Result<(Arc<Self>, Reconciled)> {
        Self::with_store(app, manager, None).await
    }

    pub(super) async fn with_store(
        app: &App,
        manager: Arc<super::manager::Manager>,
        store: Option<volumes::Store>,
    ) -> anyhow::Result<(Arc<Self>, Reconciled)> {
        let qemu = Arc::new(Self {
            store,
            manager,
            host: this_host(),
        });
        let done = reconcile(app, &*qemu).await?;
        recycle::keep(app, &qemu, recycle::EVERY, recycle::GRACE);
        if let Some(store) = &qemu.store {
            store.maintain().await;
            let weak = Arc::downgrade(&qemu);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    let Some(qemu) = weak.upgrade() else { break };
                    if let Some(store) = &qemu.store {
                        store.maintain().await;
                    }
                }
            });
        }
        Ok((qemu, done))
    }
}

/// At startup: if this host is ready for sandboxes, build the QEMU manager in
/// the service's delegated cgroup, reap what an earlier process left and
/// return the supervisor. A host that is not ready, or whose manager or
/// cleanup fails, gets none and runs without sandboxes.
pub async fn prepare(app: &App) -> Option<Arc<Qemu>> {
    let settings = super::readiness::Settings::from_env(|name| std::env::var_os(name));
    let checked = settings.clone();
    let report = tokio::task::spawn_blocking(move || super::readiness::check(&checked))
        .await
        .ok()?;
    if !report.ready() {
        tracing::info!(
            event = "sandbox.start",
            outcome = "off",
            "this host is not ready for sandboxes; hoot check says why"
        );
        return None;
    }
    let manager = super::manager::Config::from_env(&settings, |name| std::env::var_os(name))
        .map_err(anyhow::Error::msg)
        .and_then(|config| {
            let tree = super::cgroup::Tree::delegate(
                std::path::Path::new("/sys/fs/cgroup"),
                std::path::Path::new("/proc/self/cgroup"),
            )?;
            let budget = std::env::var("HOOT_SANDBOX_VOLUME_BUDGET_GIB")
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .and_then(|n| n.checked_mul(1 << 30))
                .unwrap_or_default();
            let store = volumes::Store {
                host: this_host(),
                db: app.db.clone(),
                base: config.runtime.clone(),
                size: config.limits.workspace_bytes as i64,
                budget,
                qemu_img: settings.qemu_img.clone(),
                image: settings.image_sha256.clone().unwrap_or_default(),
            };
            Ok((super::manager::Manager::new(config, tree)?, store))
        });
    let started = match manager {
        Ok((manager, store)) => Qemu::with_store(app, manager, Some(store)).await,
        Err(e) => Err(e),
    };
    match started {
        Ok((qemu, done)) => {
            tracing::info!(
                event = "sandbox.start",
                outcome = "ready",
                reaped = done.reaped,
                failed = done.failed,
                "sandbox host ready"
            );
            Some(qemu)
        }
        Err(e) => {
            tracing::warn!(
                event = "sandbox.start",
                outcome = "unavailable",
                error = %e,
                "sandboxes are off on this host"
            );
            None
        }
    }
}

fn guest_id(vm: Uuid) -> String {
    vm.simple().to_string()
}

#[async_trait]
impl Supervisor for Qemu {
    type Vm = super::manager::Guest;

    fn host(&self) -> &str {
        &self.host
    }

    async fn start(&self, spec: &Spec) -> anyhow::Result<Self::Vm> {
        let reservation = self.manager.reserve()?;
        let job = hoot_sandbox_protocol::JobId::new(spec.run.to_string())?;
        let saved = match spec.volume {
            Some(request) => {
                let store = self
                    .store
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("workspace unavailable"))?;
                Some(store.attach(spec.vm, request).await?)
            }
            None => None,
        };
        self.manager
            .boot_disk(
                reservation,
                &guest_id(spec.vm),
                job,
                spec.runtimes.as_deref(),
                saved
                    .as_deref()
                    .map(|path| (path, spec.volume.is_some_and(volumes::Request::resume))),
                spec.outbound,
            )
            .await
    }

    async fn stop(&self, vm: Self::Vm) -> anyhow::Result<()> {
        let stopped = vm.stop().await;
        let id = vm.id().to_owned();
        // Dropping the guest releases its share of the host.
        drop(vm);
        // A stop that failed part way still leaves only its cgroup and files.
        self.reap_now(id).await?;
        stopped.map(drop)
    }

    async fn held(&self) -> anyhow::Result<Vec<Uuid>> {
        let manager = self.manager.clone();
        let ids = tokio::task::spawn_blocking(move || manager.held()).await??;
        let mut vms = vec![];
        for id in ids {
            match Uuid::try_parse(&id) {
                Ok(vm) => vms.push(vm),
                // Not a leased VM, so no row can name it. Reap it now.
                Err(_) => self.reap_now(id).await?,
            }
        }
        Ok(vms)
    }

    async fn reap(&self, vm: Uuid) -> anyhow::Result<()> {
        self.reap_now(guest_id(vm)).await
    }

    fn measure(&self, vm: Uuid) -> Option<super::stats::Measured> {
        Some(self.manager.measure(&guest_id(vm)))
    }
}

impl Qemu {
    async fn reap_now(&self, id: String) -> anyhow::Result<()> {
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || manager.reap(&id)).await?
    }
}

/// What [`reconcile`] did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Reconciled {
    pub reaped: usize,
    pub failed: usize,
}

/// After a worker or host restart, before any session opens on this host:
/// reap every VM this host recorded and never proved stopped, and everything
/// the supervisor still holds, then free their threads and interrupt their
/// dispatched operations. A VM that cannot be reaped keeps its thread.
pub async fn reconcile<S: Supervisor>(app: &App, supervisor: &S) -> anyhow::Result<Reconciled> {
    let recorded: Vec<Uuid> =
        sqlx::query_scalar("SELECT vm_id FROM sandbox_vms WHERE host=$1 AND state<>'stopped'")
            .bind(supervisor.host())
            .fetch_all(&app.db)
            .await?;
    let mut all: std::collections::BTreeSet<Uuid> = recorded.into_iter().collect();
    all.extend(supervisor.held().await?);
    let mut done = Reconciled::default();
    for vm in all {
        match supervisor.reap(vm).await {
            Ok(()) => {
                mark_stopped(app, vm).await?;
                done.reaped += 1;
            }
            Err(e) => {
                tracing::warn!(event = "sandbox.reconcile", outcome = "failed", vm = %vm, error = %e, "sandbox could not be reaped");
                done.failed += 1;
            }
        }
    }
    sqlx::query(
        "DELETE FROM sandbox_vms WHERE host=$1 AND state='stopped'
           AND stopped_at < clock_timestamp() - interval '7 days'",
    )
    .bind(supervisor.host())
    .execute(&app.db)
    .await?;
    Ok(done)
}

/// Before a run's reply, files and visuals go out together: if the run opened
/// a sandbox, recheck it from this delivery lease against the revisions
/// recorded at open. A denial withholds the whole delivery.
pub async fn check_delivery(app: &App, job: &Job) -> anyhow::Result<()> {
    if !policy::opened(&app.db, job.id).await? {
        return Ok(());
    }
    let decision = policy::recheck(app, job, Action::Deliver).await;
    if !decision.allowed || !volumes::deliverable(&app.db, job.id).await? {
        tracing::info!(
            event = "policy.deny",
            operation = "Sandbox.Deliver",
            reason = decision.reason,
            "sandbox result withheld"
        );
        anyhow::bail!("sandbox delivery denied");
    }
    Ok(())
}

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod tests;
