//! The production backing of `sandbox_start`: VMs from this host's QEMU
//! supervisor, each bound to the lease of the job that started it: a chat
//! run's read lease in `queue_runs` ([`Owner::Run`]) or a background
//! Implementer job's lease in `implementer_jobs` ([`Owner::Implementer`]).
//!
//! [`Live`] implements [`Lifecycle`] over [`lease::Session`]. A start opens a
//! lease session for the claimed job, which checks the policy, claims the
//! thread in `sandbox_vms` and boots the guest. A thread has one VM at a time,
//! whoever owns it: while an Implementer job's VM holds the thread, a chat
//! turn's start is refused with [`super::tools::IMPLEMENTER_HOLDS`], and any
//! other start in a held thread with [`super::tools::THREAD_BUSY`]. Nothing
//! boots for a refused start. The tools then reach the guest
//! daemon through [`Leased`], which rechecks the lease and the policy with
//! [`lease::Session::check`] before every call, so a lost lease, a paused or
//! revoked channel, a turned-off sandbox, a cancelled run or the VM's own
//! deadline stops the VM before the next call reaches it. A watchdog makes
//! the same check every tick while the VM is idle, so such a VM also stops
//! when nothing calls it. A stop closes the session, which stops the guest
//! and records the stop.
//!
//! Nothing here runs a command or reads a path on the host.
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hoot_sandbox_protocol::client::ClientError;
use hoot_sandbox_protocol::{CommandSpec, GuestLimits, OperationId, PollResult};
use tokio::sync::Mutex as AsyncMutex;

use super::lease::{self, Binding, Refused, Supervisor, Timing};
use super::ops::{Guest, GuestRun};
use super::policy::{self, Action, Lessee, Mode};
use super::repository::Repository;
use super::seed;
use super::tools::{
    IMPLEMENTER_HOLDS, Key, Lifecycle, Owner, Refusal, Start, Started, THREAD_BUSY, Target,
};
use crate::App;

/// One open lease session, until a stop takes it.
type Held<S> = Arc<AsyncMutex<Option<lease::Session<S>>>>;

/// How a VM's guest daemon is reached through its supervisor's VM handle.
pub trait Client: Supervisor {
    fn outbound_path(_vm: &Self::Vm) -> Option<std::path::PathBuf> {
        None
    }
    fn preview_path(_vm: &Self::Vm) -> Option<std::path::PathBuf> {
        None
    }
    fn client(vm: &Self::Vm) -> &hoot_sandbox_protocol::client::GuestClient;
}

impl Client for lease::Qemu {
    fn outbound_path(vm: &Self::Vm) -> Option<std::path::PathBuf> {
        vm.outbound()
    }
    fn preview_path(vm: &Self::Vm) -> Option<std::path::PathBuf> {
        vm.preview()
    }
    fn client(vm: &Self::Vm) -> &hoot_sandbox_protocol::client::GuestClient {
        vm.client()
    }
}

/// Starts and stops lease-bound VMs for [`super::tools::Sandboxes`].
pub struct Live<S: Client> {
    app: App,
    supervisor: Arc<S>,
    timing: Timing,
    /// The runtimes the verified image lists, read once at startup.
    runtimes: BTreeMap<String, String>,
    provisioning: Option<super::provision::Host>,
    open: Mutex<HashMap<String, Held<S>>>,
    disks: seed::ClaimedDisks,
}

impl<S: Client> Live<S> {
    pub fn new(
        app: App,
        supervisor: Arc<S>,
        timing: Timing,
        runtimes: BTreeMap<String, String>,
    ) -> Self {
        Self {
            app,
            supervisor,
            timing,
            runtimes,
            provisioning: None,
            open: Mutex::default(),
            disks: seed::ClaimedDisks::default(),
        }
    }

    /// A preview holds its thread's only VM for up to a day. Its requester
    /// can go on working in the thread: an allowed start ends the preview. If
    /// it does not stop in time, the start finds the thread busy.
    async fn release_preview(&self, binding: &Binding) {
        if let Err(error) = self.app.previews.release(binding).await {
            tracing::warn!(event = "sandbox.preview", outcome = "held", %error,
                "a preview did not stop for its requester's next sandbox");
        }
    }

    async fn prepare_repository(
        &self,
        start: &Start,
        args: &super::tools::RepositoryArgs,
        owner: Owner<'_>,
        binding: &Binding,
        offered: i64,
    ) -> Result<(seed::Seeded, Arc<dyn seed::Provider>), Refusal> {
        // Check the sandbox permission without reserving the run. The
        // authorized repository and sandbox revisions are recorded together
        // by Session::open once the broker has checked the target.
        let decision = policy::peek_for(
            &self.app,
            binding.lessee,
            &binding.request(Action::Open, offered),
        )
        .await;
        if !decision.allowed {
            return Err(Refusal(decision.reason));
        }
        self.release_preview(binding).await;
        // Do not redownload an archive on every Implementer retry while
        // the parent turn holds the thread. The claim after seeding is
        // still atomic and arbitrates any race with a second worker.
        if let Some(holder) = lease::thread_holder(&self.app, binding)
            .await
            .map_err(|_| Refusal("unavailable"))?
        {
            return Err(
                if binding.lessee == Lessee::Run && holder == Lessee::Implementer {
                    Refusal(IMPLEMENTER_HOLDS)
                } else {
                    Refusal(THREAD_BUSY)
                },
            );
        }
        let (job, kind) = match owner {
            Owner::Run { job, .. } => (job, seed::JobKind::Interactive),
            Owner::Implementer(lease) => {
                let job = lease
                    .origin
                    .as_deref()
                    .filter(|job| job.repository_job == Some(lease.job))
                    .ok_or(Refusal("repository_access_changed"))?;
                (job, seed::JobKind::Background { parent: job.id })
            }
        };
        if job.team_id != binding.team_id
            || job.generation != binding.generation
            || job.channel != binding.channel
            || job.root != binding.root
            || job.actor != binding.actor
            || job.scope_revision != binding.scope_revision
            || job.unattended()
            || super::volumes::request(job).is_some()
        {
            return Err(Refusal("repository_access_changed"));
        }
        let provider = crate::repositories::SeedProvider::new(&self.app, job)
            .await
            .ok_or(Refusal("select_a_connected_repository_provider"))?;
        let seed = seed::seed(
            &provider,
            &self.disks,
            seed::Request {
                repository: Some(&args.repository),
                provider: args.provider.as_deref(),
                revision: args.revision.as_deref(),
                kind,
                job: start.run,
                disk: seed::DiskId(start.disk),
            },
        )
        .await
        .map_err(|e| Refusal(e.reason()))?;
        Ok((seed, Arc::new(provider)))
    }
}

#[async_trait]
impl<S: Client> Lifecycle for Live<S> {
    fn repositories(&self) -> bool {
        true
    }

    async fn start(&self, start: &Start, owner: Option<Owner<'_>>) -> anyhow::Result<Started> {
        let Some(owner) = owner else {
            anyhow::bail!("a sandbox starts only for a claimed job");
        };
        if (start.target == Target::Repository) != start.repository.is_some() {
            return Err(Refusal("malformed_repository").into());
        }
        let key = Key {
            run: start.run,
            token: start.token,
        };
        if owner.key() != key {
            anyhow::bail!("the start does not match the claimed job");
        }
        let host = self.supervisor.host();
        let git_job = match owner {
            Owner::Run { job, .. } => Some(job),
            Owner::Implementer(_) => None,
        };
        let (binding, offered) = match owner {
            Owner::Run { job, offered } => (Binding::new(job, host, Mode::Scratch, None), offered),
            Owner::Implementer(job) => (
                Binding::implementer(job, host, Mode::Scratch, None),
                job.sandbox_revision,
            ),
        };
        let mut binding = binding.map_err(|invalid| anyhow::anyhow!("no binding: {invalid:?}"))?;
        let mut seeded = None;
        if let Some(args) = &start.repository {
            let (seed, provider) = match self
                .prepare_repository(start, args, owner, &binding, offered)
                .await
            {
                Ok(prepared) => prepared,
                Err(refused) => {
                    let mut request = binding.request(Action::Open, offered);
                    request.mode = Mode::Repository;
                    policy::deny_repository(&self.app, &request, refused.0).await;
                    return Err(refused.into());
                }
            };
            binding.mode = Mode::Repository;
            binding.repository = Some(seed.binding.target.clone());
            seeded = Some((seed, provider));
        } else if let Owner::Run { job, .. } = owner {
            binding.volume = super::volumes::request(job);
            if binding.volume.is_none()
                && self
                    .app
                    .sandbox
                    .as_ref()
                    .is_some_and(|qemu| qemu.saves_files())
            {
                binding.volume = super::volumes::automatic(&self.app, job, &binding.host).await?;
            }
            if start.require_saved && !binding.volume.is_some_and(super::volumes::Request::resume) {
                return Err(Refusal("no_saved_workspace").into());
            }
            if binding.volume.is_some() {
                crate::worker::authorized(&self.app, job, &[])
                    .await
                    .map_err(|_| Refusal("audience"))?;
            }
        }
        if seeded.is_none()
            && policy::peek_for(
                &self.app,
                binding.lessee,
                &binding.request(Action::Open, offered),
            )
            .await
            .allowed
        {
            self.release_preview(&binding).await;
        }
        let opened = lease::Session::open_with(
            &self.app,
            self.supervisor.clone(),
            binding.clone(),
            offered,
            self.timing,
            self.provisioning
                .as_ref()
                .map(|host| super::provision::Request {
                    host,
                    repository: seeded
                        .as_ref()
                        .map(|(seed, provider)| (seed, provider.as_ref())),
                    tools: &start.tools,
                }),
        )
        .await;
        let mut session = match opened {
            Ok(session) => session,
            Err(Refused::Busy) => return Err(busy(&self.app, &binding).await.into()),
            Err(Refused::Boot) if binding.volume.is_some() => {
                return Err(Refusal("workspace_unavailable").into());
            }
            Err(refused) => anyhow::bail!("not opened: {refused:?}"),
        };
        let vm = session.id().to_string();
        let limits = match session.vm() {
            Some(running) => S::client(running).info().limits,
            None => anyhow::bail!("the VM stopped before it could be used"),
        };
        let mut provisioned = session.provisioned.inventory.clone();
        if self.provisioning.is_none() {
            for (name, _) in &start.tools {
                provisioned.missing.push(super::toolset::Missing {
                    tool: name.clone(),
                    version: None,
                    reason: "downloads_disabled",
                });
            }
        }
        let mut env = session
            .provisioned
            .disk
            .as_ref()
            .map(|disk| disk.env())
            .unwrap_or_default();
        let mut runtimes = self.runtimes.clone();
        for runtime in &provisioned.runtimes {
            runtimes.insert(runtime.tool.clone(), runtime.version.clone());
        }

        let repository = seeded.as_ref().map(|(seed, provider)| {
            Arc::new(Repository {
                app: self.app.clone(),
                owner: binding.clone(),
                provider: provider.clone(),
                binding: Arc::new(seed.binding.clone()),
            })
        });
        let downloads = Arc::new(AtomicU64::new(super::outbound::JOB_BYTES));
        let git = match (&git_job, &repository) {
            (Some(job), Some(repository)) => {
                super::git::pushable(&self.app, job, &repository.binding.target).await
            }
            _ => None,
        };
        let outbound = if let Some(path) = session.vm().and_then(S::outbound_path) {
            let grant = super::outbound::Grant::new(
                self.app.clone(),
                binding,
                offered,
                repository.clone(),
                downloads.clone(),
                git,
            );
            grant
                .connect(path, session.deadline, &mut session.tunnels, &mut env)
                .await
        } else {
            false
        };
        let held: Held<S> = Arc::new(AsyncMutex::new(Some(session)));
        let running = Running::default();
        let guest = Arc::new(Leased {
            held: held.clone(),
            running: running.clone(),
            env,
            limits,
            repository: repository.clone(),
        });
        tokio::spawn(watch(
            held.clone(),
            running,
            self.timing.tick,
            repository.clone(),
        ));
        if let Some((seed, _)) = seeded {
            let result = seed::guest::send(guest.as_ref(), &seed).await;
            if let Err(reason) = result {
                let session = held.lock().await.take();
                if let Some(session) = session {
                    session.close().await;
                }
                return Err(Refusal(reason.reason()).into());
            }
        }
        self.open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(vm.clone(), held);
        Ok(Started {
            vm,
            repository,
            guest,
            runtimes,
            provisioned,
            outbound,
            downloads,
        })
    }

    async fn preview(
        &self,
        vm: &str,
        job: &crate::Job,
        op: &OperationId,
        port: u16,
        revision: i64,
    ) -> anyhow::Result<String> {
        let unavailable = || anyhow::anyhow!("preview unavailable");
        let held = self
            .open
            .lock()
            .unwrap()
            .get(vm)
            .cloned()
            .ok_or_else(unavailable)?;
        let mut guard = held.lock().await;
        let session = guard.as_mut().ok_or_else(unavailable)?;
        session.check_for(true).await.map_err(|_| unavailable())?;
        let path =
            S::preview_path(session.vm().ok_or_else(unavailable)?).ok_or_else(unavailable)?;
        let link = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let socket = tokio::net::UnixStream::connect(path).await?;
            hoot_sandbox_protocol::preview::Link::connect(socket, op, port).await
        })
        .await??;
        let grant = super::preview::Grant::prepare(
            &self.app,
            job,
            session,
            revision,
            link,
            hoot_sandbox_protocol::preview::LIFETIME,
        )
        .await?;
        session.check_for(true).await.map_err(|_| unavailable())?;
        // No await between taking the VM and installing its new watchdog.
        let session = guard.take().ok_or_else(unavailable)?;
        self.open.lock().unwrap().remove(vm);
        Ok(grant.publish(self.app.clone(), session))
    }

    async fn stop(&self, vm: &str) -> anyhow::Result<()> {
        let held = self
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(vm)
            .cloned();
        let Some(held) = held else {
            // Never started here, or already stopped and forgotten.
            return Ok(());
        };
        let session = held.lock().await.take();
        let stopped = match session {
            Some(session) => session.close().await,
            // The entry persists if a previous close failed or was cancelled.
            // Do not turn an unconfirmed stop into success on retry.
            None => false,
        };
        if !stopped {
            anyhow::bail!("the guest was not proven stopped");
        }
        self.open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(vm);
        Ok(())
    }
}

/// Why a start found its thread held. A chat turn is told when an
/// Implementer job holds the thread's VM; anything else is the thread being
/// busy.
async fn busy(app: &App, binding: &Binding) -> Refusal {
    let holder = lease::thread_holder(app, binding).await.ok().flatten();
    match (binding.lessee, holder) {
        (Lessee::Run, Some(Lessee::Implementer)) => Refusal(IMPLEMENTER_HOLDS),
        _ => Refusal(THREAD_BUSY),
    }
}

/// Check the session every `tick` until it ends or a stop takes it. A failed
/// check stops the VM. A running command counts as activity.
async fn watch<S: Client>(
    held: Held<S>,
    running: Running,
    tick: std::time::Duration,
    repository: Option<Arc<Repository>>,
) {
    loop {
        tokio::time::sleep(tick).await;
        if held.lock().await.is_none() {
            return;
        }
        // Never hold the VM lock while contacting a repository guard.
        if let Some(repo) = &repository
            && repo.check().await.is_err()
        {
            if let Some(session) = held.lock().await.as_mut() {
                session
                    .end(lease::Ended::Denied("repository_access_changed"))
                    .await;
            }
            return;
        }
        let mut guard = held.lock().await;
        let Some(session) = guard.as_mut() else {
            return;
        };
        if session.check_for(running.any()).await.is_err() {
            return;
        }
    }
}

/// The commands left running in one VM, with the time each must end by. A VM
/// with one is not idle, even while nothing reads its output.
#[derive(Clone, Default)]
struct Running(Arc<Mutex<HashMap<OperationId, Instant>>>);

impl Running {
    fn table(&self) -> std::sync::MutexGuard<'_, HashMap<OperationId, Instant>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn any(&self) -> bool {
        let mut table = self.table();
        table.retain(|_, end| *end > Instant::now());
        !table.is_empty()
    }
}

/// The guest daemon of one lease-bound VM, as the tools use it.
pub struct Leased<S: Client> {
    held: Held<S>,
    running: Running,
    env: Vec<(String, String)>,
    limits: GuestLimits,
    repository: Option<Arc<Repository>>,
}

impl<S: Client> Leased<S> {
    fn configured(&self, mut command: CommandSpec) -> CommandSpec {
        for (name, value) in &self.env {
            command.env.retain(|var| var.name != *name);
            command.env.push(hoot_sandbox_protocol::EnvVar {
                name: name.clone(),
                value: value.clone(),
            });
        }
        command
    }

    /// Recheck the lease and the policy, then make one call to the guest
    /// daemon. A failed check stops the VM, and nothing reaches the guest.
    async fn call<T>(
        &self,
        f: impl for<'a> FnOnce(
            &'a hoot_sandbox_protocol::client::GuestClient,
        ) -> futures_util::future::BoxFuture<'a, Result<T, ClientError>>,
    ) -> Result<T, ClientError> {
        if let Some(repo) = &self.repository
            && repo.check().await.is_err()
        {
            return Err(ClientError::Disconnected(
                "repository access changed".into(),
            ));
        }
        let mut held = self.held.lock().await;
        let Some(session) = held.as_mut() else {
            return Err(ClientError::Disconnected("the sandbox stopped".into()));
        };
        if let Err(ended) = session.check_for(true).await {
            return Err(ClientError::Disconnected(format!(
                "the sandbox stopped: {ended:?}"
            )));
        }
        let Some(vm) = session.vm() else {
            return Err(ClientError::Disconnected("the sandbox stopped".into()));
        };
        f(S::client(vm)).await
    }
}

#[async_trait]
impl<S: Client> Guest for Leased<S> {
    fn limits(&self) -> GuestLimits {
        self.limits
    }

    async fn start(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<Box<dyn GuestRun>, ClientError> {
        // The handle owns its channel, so the stream outlives this call and
        // the lock; the next call checks the lease again.
        let command = self.configured(command);
        self.call(|client| {
            Box::pin(async move {
                let handle = match rerun_of {
                    Some(earlier) => client.rerun(op, earlier, command).await?,
                    None => client.exec(op, command).await?,
                };
                Ok(Box::new(handle) as Box<dyn GuestRun>)
            })
        })
        .await
    }

    async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        let ended = op.clone();
        let result = self.call(|client| Box::pin(client.cancel(op))).await;
        if result.is_ok() {
            self.running.table().remove(&ended);
        }
        result
    }

    async fn start_detached(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<bool, ClientError> {
        let command = self.configured(command);
        let id = op.clone();
        let end = Instant::now() + Duration::from_millis(command.timeout_ms);
        let result = self
            .call(|client| {
                Box::pin(async move {
                    match rerun_of {
                        Some(earlier) => client.start_rerun(op, earlier, command).await,
                        None => client.start(op, command).await,
                    }
                })
            })
            .await;
        if result.is_ok() {
            self.running.table().insert(id, end);
        }
        result
    }

    async fn poll(
        &self,
        op: OperationId,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, ClientError> {
        let id = op.clone();
        let result = self
            .call(|client| Box::pin(client.poll(op, stdout_offset, stderr_offset, max_bytes)))
            .await;
        if result.as_ref().is_ok_and(|poll| poll.finished.is_some()) {
            self.running.table().remove(&id);
        }
        result
    }
}

/// `app` for a supervisor installed in `app.sandboxes`: the supervisor never
/// reaches the table it backs, so its copy holds none, and the two do not keep
/// each other alive.
pub(crate) fn without_sandboxes(app: &App) -> App {
    let mut app = app.clone();
    app.sandboxes = Arc::default();
    app
}

/// Back `app.sandboxes` with this host's QEMU supervisor, when it has one,
/// and turn on the background Implementer runner with it. Returns whether the
/// sandbox tools can now be offered.
///
/// `app.sandbox` is set only on a host that passed every readiness check
/// ([`super::readiness::check`]) and whose leftover VMs were reaped, so a host
/// without KVM keeps both off.
pub async fn install(app: &App) -> bool {
    let Some(qemu) = app.sandbox.clone() else {
        return false;
    };
    let settings = super::readiness::Settings::from_env(|name| std::env::var_os(name));
    let provisioning = match super::provision::Host::from_env(&settings, |name| {
        std::env::var_os(name)
    }) {
        Ok(host) => host,
        Err(error) => {
            tracing::error!(event="sandbox.provision",%error,"Invalid sandbox provisioning settings");
            return false;
        }
    };
    let runtimes = tokio::task::spawn_blocking(move || super::readiness::runtimes(&settings))
        .await
        .unwrap_or_default();
    let mut live = Live::new(without_sandboxes(app), qemu, Timing::default(), runtimes);
    live.provisioning = provisioning;
    let installed = app.sandboxes.install(Arc::new(live));
    let opted_in = cfg!(test) || std::env::var_os("HOOT_BACKGROUND_IMPLEMENTER").is_some();
    if installed && opted_in {
        // Implementer jobs bind their VMs to their own lease through the same
        // supervisor, so the runner starts only with it.
        app.implementer.enable();
        tracing::info!(
            event = "implementer.runner",
            outcome = "on",
            "background Implementer jobs run on this host"
        );
    }
    installed
}

#[cfg(test)]
mod db_tests;
