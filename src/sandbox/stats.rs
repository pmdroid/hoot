//! What each running VM uses, for the admin page.
//!
//! Only the process that owns a VM can measure it, and any Hoot process can
//! serve the page. So the owner writes a sample to the VM's row on every
//! round of [`super::recycle::keep`], and the page reads the rows.
use super::lease::Supervisor;
use crate::App;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

/// A row without a sample this recent has no process looking after it.
pub(crate) const FRESH: Duration = Duration::from_secs(60);

/// What the host's kernel reports for one VM now, and what the VM may use.
/// A figure the host cannot read is left out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Measured {
    pub vcpus: u8,
    /// CPU time used since the VM started.
    pub cpu_usec: Option<u64>,
    /// Host memory of the VM's group: the guest's memory and QEMU's own.
    pub memory_bytes: Option<u64>,
    pub memory_limit_bytes: u64,
    /// Host disk the workspace takes, which is less than its size.
    pub disk_bytes: Option<u64>,
    pub disk_limit_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Stats {
    /// The VM stops by then even if its work is not done.
    pub ends_at: DateTime<Utc>,
    pub preview: Option<Preview>,
    pub vcpus: Option<u8>,
    /// Use since the previous sample, of all the VM's CPUs together.
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub memory_limit_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
    pub disk_limit_bytes: Option<u64>,
}

/// The preview link that holds a VM.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Preview {
    pub ends_at: DateTime<Utc>,
    /// It ends by then if nobody visits it.
    pub idle_ends_at: DateTime<Utc>,
}

/// The wall clock time of `at`.
pub(super) fn wall(at: Instant) -> DateTime<Utc> {
    let (now, clock) = (Instant::now(), Utc::now());
    if at >= now {
        clock + (at - now)
    } else {
        clock - (now - at)
    }
}

/// Remembers each VM's CPU time from the previous round.
#[derive(Default)]
pub(super) struct Sampler(HashMap<Uuid, (Instant, u64)>);

impl Sampler {
    pub(super) async fn publish<S: Supervisor>(&mut self, app: &App, supervisor: &S) {
        let vms = app.vms.deadlines();
        let previews = app.previews.held();
        self.0.retain(|vm, _| vms.contains_key(vm));
        for (vm, deadline) in vms {
            let measured = supervisor.measure(vm);
            let stats = Stats {
                ends_at: wall(deadline),
                preview: previews.get(&vm).copied(),
                vcpus: measured.map(|m| m.vcpus),
                cpu_percent: measured.and_then(|m| self.cpu(vm, m.vcpus, m.cpu_usec?)),
                memory_bytes: measured.and_then(|m| m.memory_bytes),
                memory_limit_bytes: measured.map(|m| m.memory_limit_bytes),
                disk_bytes: measured.and_then(|m| m.disk_bytes),
                disk_limit_bytes: measured.map(|m| m.disk_limit_bytes),
            };
            let written = sqlx::query(
                "UPDATE sandbox_vms SET stats=$2, stats_at=clock_timestamp()
                 WHERE vm_id=$1 AND state<>'stopped'",
            )
            .bind(vm)
            .bind(sqlx::types::Json(&stats))
            .execute(&app.db)
            .await;
            if let Err(e) = written {
                tracing::debug!(event = "sandbox.stats", outcome = "failed", vm = %vm, error = %e, "sandbox stats not recorded");
            }
        }
    }

    fn cpu(&mut self, vm: Uuid, vcpus: u8, usec: u64) -> Option<f64> {
        let now = Instant::now();
        let (at, before) = self.0.insert(vm, (now, usec))?;
        let available = (now - at).as_micros() as f64 * f64::from(vcpus);
        (available > 0.0)
            .then(|| (usec.saturating_sub(before) as f64 / available * 100.0).min(100.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn cpu_use_is_the_share_of_every_cpu_since_the_last_sample() {
        let mut sampler = Sampler::default();
        let vm = Uuid::new_v4();
        assert_eq!(sampler.cpu(vm, 2, 5_000_000), None);
        tokio::time::advance(Duration::from_secs(10)).await;
        // Five of the twenty CPU seconds that two CPUs had.
        assert_eq!(sampler.cpu(vm, 2, 10_000_000), Some(25.0));
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(sampler.cpu(vm, 2, 10_000_000), Some(0.0));
    }
}
