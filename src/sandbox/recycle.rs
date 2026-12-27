//! Every VM this process started and has not yet proven stopped.
//!
//! A VM's owner stops it when the work ends or its time is up. That can fail:
//! the guest may not die on the first try, PostgreSQL may not take the
//! record, a boot may be cancelled part way, or the owner may be stuck in a
//! call. The VM is listed here before its row exists and leaves the list
//! only once it is stopped and recorded, so [`keep`] can finish what the
//! owner could not. Without it a leftover VM held its host's room and its
//! thread until the next restart.
//!
//! The list covers this process only. VMs of an earlier process are reaped
//! by [`super::lease::reconcile`], and another process on the same machine
//! looks after its own.
use super::{
    lease::{Supervisor, mark_stopped},
    stats::Sampler,
};
use crate::App;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

/// How often [`keep`] looks.
pub(super) const EVERY: Duration = Duration::from_secs(10);
/// How long after its limit an owner has to stop its VM itself.
pub(super) const GRACE: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Vms(Mutex<HashMap<Uuid, Entry>>);

struct Entry {
    deadline: Instant,
    /// Nobody will stop this VM any more.
    abandoned: bool,
}

impl Vms {
    /// List `vm`, which must stop by `deadline`, until its owner proves that
    /// it did.
    pub(super) fn own(self: &Arc<Self>, vm: Uuid, deadline: Instant) -> Owned {
        self.0.lock().unwrap().insert(
            vm,
            Entry {
                deadline,
                abandoned: false,
            },
        );
        Owned {
            vms: self.clone(),
            vm,
        }
    }

    /// When each VM still listed must stop.
    pub(super) fn deadlines(&self) -> HashMap<Uuid, Instant> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(vm, e)| (*vm, e.deadline))
            .collect()
    }

    fn due(&self, grace: Duration) -> Vec<(Uuid, bool)> {
        let now = Instant::now();
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, e)| e.abandoned || now >= e.deadline + grace)
            .map(|(vm, e)| (*vm, e.abandoned))
            .collect()
    }
}

impl Owned {
    pub(super) fn extend(&self, deadline: Instant) {
        if let Some(entry) = self.vms.0.lock().unwrap().get_mut(&self.vm) {
            entry.deadline = deadline;
        }
    }
}

/// An owner's hold on its entry. Dropping it without [`Owned::stopped`]
/// leaves the VM to [`keep`].
pub(super) struct Owned {
    vms: Arc<Vms>,
    vm: Uuid,
}

impl Owned {
    /// The VM is proven gone and its row says so, or it never had one.
    pub(super) fn stopped(self) {
        self.vms.0.lock().unwrap().remove(&self.vm);
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if let Some(entry) = self.vms.0.lock().unwrap().get_mut(&self.vm) {
            entry.abandoned = true;
        }
    }
}

/// Stop what this process left behind, and record what its VMs use, for as
/// long as `supervisor` exists.
pub(super) fn keep<S: Supervisor>(
    app: &App,
    supervisor: &Arc<S>,
    every: Duration,
    grace: Duration,
) {
    let (app, supervisor) = (app.clone(), Arc::downgrade(supervisor));
    tokio::spawn(async move {
        let mut sampler = Sampler::default();
        loop {
            tokio::time::sleep(every).await;
            let Some(supervisor) = supervisor.upgrade() else {
                break;
            };
            sweep(&app, &*supervisor, grace).await;
            sampler.publish(&app, &*supervisor).await;
        }
    });
}

async fn sweep<S: Supervisor>(app: &App, supervisor: &S, grace: Duration) {
    for (vm, abandoned) in app.vms.due(grace) {
        let reason = if abandoned { "abandoned" } else { "overdue" };
        // The guest goes first. It must not outlive an unreachable database.
        if let Err(e) = supervisor.reap(vm).await {
            tracing::warn!(event = "sandbox.recycle", outcome = "failed", reason, vm = %vm, error = %e, "sandbox could not be stopped; trying again");
            continue;
        }
        if mark_stopped(app, vm).await.is_err() {
            tracing::warn!(event = "sandbox.recycle", outcome = "unrecorded", reason, vm = %vm, "sandbox stopped but not recorded; trying again");
            continue;
        }
        app.vms.0.lock().unwrap().remove(&vm);
        tracing::info!(event = "sandbox.recycle", outcome = "stopped", reason, vm = %vm, "sandbox recycled");
    }
}
