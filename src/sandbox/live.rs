//! The production backing of `sandbox_start`: VMs from this host's QEMU
//! supervisor, each bound to the queue lease of the job that started it.
//!
//! [`Live`] implements [`Lifecycle`] over [`lease::Session`]. A start opens a
//! lease session for the claimed job, which checks the policy, claims the
//! thread in `sandbox_vms` and boots the guest. The tools then reach the guest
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
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use hoot_sandbox_protocol::client::ClientError;
use hoot_sandbox_protocol::{CommandSpec, GuestLimits, OperationId, PollResult};
use tokio::sync::Mutex as AsyncMutex;

use super::lease::{self, Binding, Supervisor, Timing};
use super::ops::{Guest, GuestRun};
use super::policy::Mode;
use super::tools::{Lifecycle, Owner, Start, Started, Target};
use crate::App;

/// One open lease session, until a stop takes it.
type Held<S> = Arc<AsyncMutex<Option<lease::Session<S>>>>;

/// How a VM's guest daemon is reached through its supervisor's VM handle.
pub trait Client: Supervisor {
    fn client(vm: &Self::Vm) -> &hoot_sandbox_protocol::client::GuestClient;
}

impl Client for lease::Qemu {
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
    open: Mutex<HashMap<String, Held<S>>>,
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
            open: Mutex::default(),
        }
    }
}

#[async_trait]
impl<S: Client> Lifecycle for Live<S> {
    async fn start(&self, start: &Start, owner: Option<Owner<'_>>) -> anyhow::Result<Started> {
        let Some(owner) = owner else {
            anyhow::bail!("a sandbox starts only for a claimed job");
        };
        if start.target != Target::Scratch {
            anyhow::bail!("only scratch workspaces start");
        }
        let job = owner.job;
        if (job.id, job.token) != (start.run, start.token) {
            anyhow::bail!("the start does not match the claimed job");
        }
        let binding = Binding::new(job, self.supervisor.host(), Mode::Scratch, None)
            .map_err(|invalid| anyhow::anyhow!("no binding: {invalid:?}"))?;
        let session = lease::Session::open(
            &self.app,
            self.supervisor.clone(),
            binding,
            owner.offered,
            self.timing,
        )
        .await
        .map_err(|refused| anyhow::anyhow!("not opened: {refused:?}"))?;
        let vm = session.id().to_string();
        let limits = match session.vm() {
            Some(running) => S::client(running).info().limits,
            None => anyhow::bail!("the VM stopped before it could be used"),
        };
        let held: Held<S> = Arc::new(AsyncMutex::new(Some(session)));
        tokio::spawn(watch(held.clone(), self.timing.tick));
        self.open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(vm.clone(), held.clone());
        Ok(Started {
            vm,
            guest: Arc::new(Leased { held, limits }),
            runtimes: self.runtimes.clone(),
        })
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
            None => true,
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

/// Check the session every `tick` until it ends or a stop takes it. A failed
/// check stops the VM.
async fn watch<S: Client>(held: Held<S>, tick: std::time::Duration) {
    loop {
        tokio::time::sleep(tick).await;
        let mut guard = held.lock().await;
        let Some(session) = guard.as_mut() else {
            return;
        };
        if session.check().await.is_err() {
            return;
        }
    }
}

/// The guest daemon of one lease-bound VM, as the tools use it.
pub struct Leased<S: Client> {
    held: Held<S>,
    limits: GuestLimits,
}

impl<S: Client> Leased<S> {
    /// Recheck the lease and the policy, then make one call to the guest
    /// daemon. A failed check stops the VM, and nothing reaches the guest.
    async fn call<T>(
        &self,
        f: impl for<'a> FnOnce(
            &'a hoot_sandbox_protocol::client::GuestClient,
        ) -> futures_util::future::BoxFuture<'a, Result<T, ClientError>>,
    ) -> Result<T, ClientError> {
        let mut held = self.held.lock().await;
        let Some(session) = held.as_mut() else {
            return Err(ClientError::Disconnected("the sandbox stopped".into()));
        };
        if let Err(ended) = session.check().await {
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
        self.call(|client| Box::pin(client.cancel(op))).await
    }

    async fn start_detached(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<bool, ClientError> {
        self.call(|client| {
            Box::pin(async move {
                match rerun_of {
                    Some(earlier) => client.start_rerun(op, earlier, command).await,
                    None => client.start(op, command).await,
                }
            })
        })
        .await
    }

    async fn poll(
        &self,
        op: OperationId,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, ClientError> {
        self.call(|client| Box::pin(client.poll(op, stdout_offset, stderr_offset, max_bytes)))
            .await
    }
}

/// Back `app.sandboxes` with this host's QEMU supervisor, when it has one.
/// Returns whether the sandbox tools can now be offered.
pub async fn install(app: &App) -> bool {
    let Some(qemu) = app.sandbox.clone() else {
        return false;
    };
    let settings = super::readiness::Settings::from_env(|name| std::env::var_os(name));
    let runtimes = tokio::task::spawn_blocking(move || super::readiness::runtimes(&settings))
        .await
        .unwrap_or_default();
    app.sandboxes.install(Arc::new(Live::new(
        app.clone(),
        qemu,
        Timing::default(),
        runtimes,
    )))
}

#[cfg(test)]
mod db_tests;
