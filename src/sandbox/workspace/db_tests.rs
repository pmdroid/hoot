//! Opening scratch workspaces against PostgreSQL, with a fake VM supervisor.
use super::*;
use crate::sandbox::lease::Spec;
use crate::sandbox::policy::db_tests::{claim, claim_at, setup, toggle};
use anyhow::Result;
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const HOST: &str = "host-1";

const TIMING: Timing = Timing {
    tick: Duration::from_millis(20),
    lifetime: Duration::from_secs(60),
};

/// Records what it was asked to start and which VMs it still holds.
#[derive(Default)]
struct Fake {
    starts: Mutex<Vec<(Uuid, Uuid, Mode)>>,
    held: Mutex<BTreeSet<Uuid>>,
    fail: AtomicBool,
}

#[async_trait::async_trait]
impl Supervisor for Fake {
    type Vm = Uuid;

    fn host(&self) -> &str {
        HOST
    }

    async fn start(&self, spec: &Spec) -> anyhow::Result<Uuid> {
        // Let a concurrent open reach the run's lock while this one boots.
        tokio::task::yield_now().await;
        let mut starts = self.starts.lock().unwrap();
        // A VM, and with it its disk, is never started twice.
        assert!(starts.iter().all(|(vm, _, _)| *vm != spec.vm));
        starts.push((spec.vm, spec.run, spec.mode));
        anyhow::ensure!(
            !self.fail.load(Ordering::SeqCst),
            "qemu exited: /srv/hoot/private/{}",
            spec.vm
        );
        self.held.lock().unwrap().insert(spec.vm);
        Ok(spec.vm)
    }

    async fn stop(&self, vm: &Uuid) -> anyhow::Result<()> {
        self.reap(*vm).await
    }

    async fn held(&self) -> anyhow::Result<Vec<Uuid>> {
        Ok(self.held.lock().unwrap().iter().copied().collect())
    }

    async fn reap(&self, vm: Uuid) -> anyhow::Result<()> {
        self.held.lock().unwrap().remove(&vm);
        Ok(())
    }
}

impl Fake {
    fn starts(&self) -> Vec<(Uuid, Uuid, Mode)> {
        self.starts.lock().unwrap().clone()
    }
    fn holds(&self) -> usize {
        self.held.lock().unwrap().len()
    }
}

fn sandboxes() -> (Arc<Fake>, Sandboxes<Fake>) {
    let fake = Arc::new(Fake::default());
    (fake.clone(), Sandboxes::new(fake, TIMING))
}

/// Channel C1 with the sandbox on at revision 1, no repository access and no
/// provider or plugin connection.
async fn scratch_only(db: sqlx::PgPool) -> Result<(App, Arc<crate::fixtures::FakeProviders>)> {
    let (app, providers) = setup(db).await?;
    toggle(&app, true, 0).await?;
    sqlx::query("UPDATE channel_settings SET repository_allowlist='{}'")
        .execute(&app.db)
        .await?;
    sqlx::query("DELETE FROM channel_grants")
        .execute(&app.db)
        .await?;
    sqlx::query("DELETE FROM connection_credentials")
        .execute(&app.db)
        .await?;
    Ok((app, providers))
}

const SCRATCH: Outcome = Outcome::Opened(Workspace::Scratch {});

async fn recorded(app: &App) -> Result<Vec<(Uuid, String)>> {
    Ok(
        sqlx::query_as("SELECT run_id, mode FROM sandbox_runs ORDER BY opened_at")
            .fetch_all(&app.db)
            .await?,
    )
}

async fn vms(app: &App) -> Result<Vec<(Uuid, Uuid, String)>> {
    Ok(
        sqlx::query_as("SELECT vm_id, run_id, mode FROM sandbox_vms ORDER BY started_at")
            .fetch_all(&app.db)
            .await?,
    )
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn scratch_opens_an_empty_workspace_without_a_provider(db: sqlx::PgPool) -> Result<()> {
    let (app, providers) = scratch_only(db).await?;
    let (fake, sandboxes) = sandboxes();
    let job = claim(&app, "200.000001").await?;

    // Two opens racing in one run start one VM and agree on it.
    let (empty, none) = (json!({}), Value::Null);
    let (a, b) = tokio::join!(
        sandboxes.open(&app, &job, &empty, 1),
        sandboxes.open(&app, &job, &none, 1),
    );
    assert_eq!((a, b), (SCRATCH, SCRATCH));
    let starts = fake.starts();
    assert_eq!(starts.len(), 1);
    let (vm, run, mode) = starts[0];
    assert_eq!((run, mode), (job.id, Mode::Scratch));
    assert_eq!(sandboxes.session(job.id).await.map(|s| s.id()), Some(vm));
    assert_eq!(recorded(&app).await?, [(job.id, "scratch".to_owned())]);
    assert_eq!(vms(&app).await?, [(vm, job.id, "scratch".to_owned())]);

    // Nothing reached a provider, a repository, a token exchange or an
    // outside service.
    assert!(providers.calls.lock().unwrap().is_empty());
    assert!(providers.reads.lock().unwrap().is_empty());
    assert!(providers.prompts.lock().unwrap().is_empty());
    assert!(providers.external.lock().unwrap().is_empty());
    assert!(providers.grants.lock().unwrap().is_empty());
    assert!(providers.refresh_scope.lock().unwrap().is_none());

    // Completion stops the VM and deletes its disk, once.
    assert!(sandboxes.close(job.id).await);
    assert!(sandboxes.close(job.id).await);
    assert_eq!(fake.holds(), 0);
    assert!(sandboxes.session(job.id).await.is_none());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn every_run_gets_its_own_new_disk(db: sqlx::PgPool) -> Result<()> {
    let (app, _) = scratch_only(db).await?;
    let (fake, sandboxes) = sandboxes();
    let first = claim(&app, "200.000002").await?;
    let other_thread = claim(&app, "200.000003").await?;
    assert_eq!(sandboxes.open(&app, &first, &json!({}), 1).await, SCRATCH);
    assert_eq!(
        sandboxes.open(&app, &other_thread, &json!({}), 1).await,
        SCRATCH
    );
    assert!(sandboxes.close(first.id).await);

    // A later run in the same thread starts clean: a new VM on a new disk.
    // Nothing of the earlier run is passed on.
    let later = claim_at(&app, "200.000002", "200.000009").await?;
    assert_eq!(sandboxes.open(&app, &later, &json!({}), 1).await, SCRATCH);
    let starts = fake.starts();
    let ids: BTreeSet<Uuid> = starts.iter().map(|(vm, _, _)| *vm).collect();
    assert_eq!(ids.len(), 3);
    let runs: Vec<Uuid> = starts.iter().map(|(_, run, _)| *run).collect();
    assert_eq!(runs, [first.id, other_thread.id, later.id]);
    assert!(starts.iter().all(|(_, _, mode)| *mode == Mode::Scratch));
    assert_eq!(fake.holds(), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn repository_requests_are_refused_and_never_fall_back(db: sqlx::PgPool) -> Result<()> {
    let (app, providers) = scratch_only(db).await?;
    let (fake, sandboxes) = sandboxes();
    let job = claim(&app, "200.000004").await?;
    let cases = [
        (
            json!({"repository": "pmdroid/hoot"}),
            "repository_unavailable",
        ),
        (
            json!({"repository": "pmdroid/hoot", "revision": "abc"}),
            "repository_unavailable",
        ),
        (json!({"repository": ""}), "malformed_repository"),
        (json!({"repository": null}), "malformed_repository"),
        (json!({"repository": "../../etc"}), "malformed_repository"),
        (json!({"ref": "main"}), "repository_metadata"),
        (json!({"path": "src"}), "repository_metadata"),
    ];
    for (args, reason) in &cases {
        assert_eq!(
            sandboxes.open(&app, &job, args, 1).await,
            Outcome::Refused(reason),
            "{args}"
        );
    }
    assert_eq!(
        sandboxes.open(&app, &job, &json!({"image": "x"}), 1).await,
        Outcome::Refused("unknown_argument")
    );
    // No VM, no recorded sandbox, nothing to run a command in.
    assert!(fake.starts().is_empty());
    assert!(sandboxes.session(job.id).await.is_none());
    assert!(recorded(&app).await?.is_empty());
    assert!(vms(&app).await?.is_empty());
    assert_eq!(
        policy::recheck(&app, &job, policy::Action::Exec)
            .await
            .reason,
        "not_open"
    );
    assert!(providers.calls.lock().unwrap().is_empty());
    assert!(providers.external.lock().unwrap().is_empty());

    // Each repository request was audited as one, with no repository named.
    let audited: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT action, reason, sandbox_mode FROM audit_log
         WHERE run_id=$1 AND operation='Sandbox.Open' ORDER BY id",
    )
    .bind(job.id)
    .fetch_all(&app.db)
    .await?;
    let denied = (
        "access.deny".to_owned(),
        "repository_unavailable".to_owned(),
        Some("repository".to_owned()),
    );
    assert_eq!(audited, vec![denied; cases.len()]);
    let named: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE row_to_json(audit_log)::text LIKE '%pmdroid%'",
    )
    .fetch_one(&app.db)
    .await?;
    assert_eq!(named, 0);

    // Only an explicit scratch call opens scratch, and it opens it clean.
    assert_eq!(sandboxes.open(&app, &job, &json!({}), 1).await, SCRATCH);
    // Once scratch is open, a repository request still cannot attach one.
    assert_eq!(
        sandboxes
            .open(&app, &job, &json!({"repository": "pmdroid/hoot"}), 1)
            .await,
        Outcome::Refused("repository_unavailable")
    );
    assert_eq!(fake.starts().len(), 1);
    assert_eq!(recorded(&app).await?, [(job.id, "scratch".to_owned())]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn nothing_starts_without_permission_and_a_failed_start_keeps_nothing(
    db: sqlx::PgPool,
) -> Result<()> {
    let (app, _) = setup(db).await?;
    let (fake, sandboxes) = sandboxes();
    let job = claim(&app, "200.000005").await?;
    // Off by default.
    assert_eq!(
        sandboxes.open(&app, &job, &json!({}), 0).await,
        Outcome::Refused("sandbox_off")
    );
    // Offered under an older revision than the channel's.
    toggle(&app, true, 0).await?;
    assert_eq!(
        sandboxes.open(&app, &job, &json!({}), 0).await,
        Outcome::Refused("stale_sandbox")
    );
    assert!(fake.starts().is_empty());

    // A VM that fails to start leaves no sandbox and shows no host detail.
    fake.fail.store(true, Ordering::SeqCst);
    let failed = sandboxes.open(&app, &job, &json!({}), 1).await;
    assert_eq!(failed, Outcome::Refused("start_failed"));
    assert!(!failed.to_json().to_string().contains("/srv"));
    assert!(sandboxes.session(job.id).await.is_none());
    // Trying again starts another new VM.
    fake.fail.store(false, Ordering::SeqCst);
    assert_eq!(sandboxes.open(&app, &job, &json!({}), 1).await, SCRATCH);
    let starts = fake.starts();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].0, starts[1].0);

    // Turning the sandbox off stops the open VM on the next open.
    toggle(&app, false, 1).await?;
    assert_eq!(
        sandboxes.open(&app, &job, &json!({}), 1).await,
        Outcome::Refused("sandbox_off")
    );
    assert_eq!(fake.holds(), 0);

    // After close, an open that was waiting cannot start a VM nobody stops.
    // The VM was already stopped, so close has nothing left to prove.
    let slot = sandboxes.slot(job.id);
    sandboxes.close(job.id).await;
    assert!(matches!(*slot.lock().await, State::Closed));
    assert_eq!(fake.holds(), 0);
    Ok(())
}
