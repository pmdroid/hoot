//! Opening scratch workspaces against PostgreSQL, with a fake VM backend.
use super::*;
use crate::sandbox::policy::db_tests::{claim, claim_at, setup, toggle};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};

/// Records what it was asked to start and stop. Each VM gets a new id.
#[derive(Default)]
struct FakeBackend {
    starts: Mutex<Vec<Start>>,
    stops: Mutex<Vec<String>>,
    fail: AtomicBool,
}

#[async_trait::async_trait]
impl Backend for FakeBackend {
    async fn start(&self, start: &Start) -> anyhow::Result<String> {
        // Let a concurrent open reach the run's lock while this one boots.
        tokio::task::yield_now().await;
        let mut starts = self.starts.lock().unwrap();
        // A disk id is never handed out twice.
        assert!(starts.iter().all(|s| s.disk != start.disk));
        starts.push(*start);
        if self.fail.load(Ordering::SeqCst) {
            anyhow::bail!("qemu exited: /srv/hoot/private/{}", start.disk);
        }
        Ok(format!("vm-{}", starts.len()))
    }
    async fn stop(&self, vm: &str) -> anyhow::Result<()> {
        self.stops.lock().unwrap().push(vm.to_owned());
        Ok(())
    }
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

fn opened(outcome: Outcome) -> Opened {
    match outcome {
        Outcome::Opened(opened) => opened,
        other => panic!("expected an open sandbox, got {other:?}"),
    }
}

async fn recorded(app: &App) -> Result<Vec<(Uuid, String)>> {
    Ok(
        sqlx::query_as("SELECT run_id, mode FROM sandbox_runs ORDER BY opened_at")
            .fetch_all(&app.db)
            .await?,
    )
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn scratch_opens_an_empty_workspace_without_a_provider(db: sqlx::PgPool) -> Result<()> {
    let (app, providers) = scratch_only(db).await?;
    let backend = FakeBackend::default();
    let sandboxes = Sandboxes::default();
    let job = claim(&app, "200.000001").await?;

    // Two opens racing in one run start one VM and agree on it.
    let (empty, none) = (json!({}), Value::Null);
    let (a, b) = tokio::join!(
        sandboxes.open(&app, &job, &empty, 1, &backend),
        sandboxes.open(&app, &job, &none, 1, &backend),
    );
    let (a, b) = (opened(a), opened(b));
    assert_eq!(a, b);
    assert_eq!(a.workspace, Workspace::Scratch {});
    let starts = backend.starts.lock().unwrap().clone();
    assert_eq!(
        starts,
        [Start {
            run: job.id,
            workspace: Workspace::Scratch {},
            disk: a.disk,
        }]
    );
    assert_eq!(sandboxes.get(job.id).await, Some(a.clone()));
    assert_eq!(recorded(&app).await?, [(job.id, "scratch".to_owned())]);

    // Nothing reached a provider, a repository, a token exchange or an
    // outside service.
    assert!(providers.calls.lock().unwrap().is_empty());
    assert!(providers.reads.lock().unwrap().is_empty());
    assert!(providers.prompts.lock().unwrap().is_empty());
    assert!(providers.external.lock().unwrap().is_empty());
    assert!(providers.grants.lock().unwrap().is_empty());
    assert!(providers.refresh_scope.lock().unwrap().is_none());

    // Completion stops the VM and deletes its disk, once.
    sandboxes.close(job.id, &backend).await?;
    sandboxes.close(job.id, &backend).await?;
    assert_eq!(*backend.stops.lock().unwrap(), std::slice::from_ref(&a.vm));
    assert_eq!(sandboxes.get(job.id).await, None);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn every_run_gets_its_own_new_disk(db: sqlx::PgPool) -> Result<()> {
    let (app, _) = scratch_only(db).await?;
    let backend = FakeBackend::default();
    let sandboxes = Sandboxes::default();
    let first = claim(&app, "200.000002").await?;
    let other_thread = claim(&app, "200.000003").await?;
    let a = opened(sandboxes.open(&app, &first, &json!({}), 1, &backend).await);
    let b = opened(
        sandboxes
            .open(&app, &other_thread, &json!({}), 1, &backend)
            .await,
    );
    assert_ne!(a.disk, b.disk);
    assert_ne!(a.vm, b.vm);
    sandboxes.close(first.id, &backend).await?;

    // A later run in the same thread starts clean: a new disk, a new VM.
    // Nothing of the earlier run is passed on.
    let later = claim_at(&app, "200.000002", "200.000009").await?;
    let c = opened(sandboxes.open(&app, &later, &json!({}), 1, &backend).await);
    assert_ne!(c.disk, a.disk);
    assert_ne!(c.vm, a.vm);
    assert_eq!(backend.starts.lock().unwrap().len(), 3);
    assert_eq!(sandboxes.get(first.id).await, None);
    assert_eq!(sandboxes.get(other_thread.id).await, Some(b));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn repository_requests_are_refused_and_never_fall_back(db: sqlx::PgPool) -> Result<()> {
    let (app, providers) = scratch_only(db).await?;
    let backend = FakeBackend::default();
    let sandboxes = Sandboxes::default();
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
            sandboxes.open(&app, &job, args, 1, &backend).await,
            Outcome::Refused(reason),
            "{args}"
        );
    }
    assert_eq!(
        sandboxes
            .open(&app, &job, &json!({"image": "x"}), 1, &backend)
            .await,
        Outcome::Refused("unknown_argument")
    );
    // No VM, no recorded sandbox, nothing to run a command in.
    assert!(backend.starts.lock().unwrap().is_empty());
    assert_eq!(sandboxes.get(job.id).await, None);
    assert!(recorded(&app).await?.is_empty());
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
    let scratch = opened(sandboxes.open(&app, &job, &json!({}), 1, &backend).await);
    assert_eq!(scratch.workspace, Workspace::Scratch {});
    // Once scratch is open, a repository request still cannot attach one.
    assert_eq!(
        sandboxes
            .open(
                &app,
                &job,
                &json!({"repository": "pmdroid/hoot"}),
                1,
                &backend
            )
            .await,
        Outcome::Refused("repository_unavailable")
    );
    assert_eq!(backend.starts.lock().unwrap().len(), 1);
    assert_eq!(recorded(&app).await?, [(job.id, "scratch".to_owned())]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn nothing_starts_without_permission_and_a_failed_start_keeps_nothing(
    db: sqlx::PgPool,
) -> Result<()> {
    let (app, _) = setup(db).await?;
    let backend = FakeBackend::default();
    let sandboxes = Sandboxes::default();
    let job = claim(&app, "200.000005").await?;
    // Off by default.
    assert_eq!(
        sandboxes.open(&app, &job, &json!({}), 0, &backend).await,
        Outcome::Refused("sandbox_off")
    );
    // Offered under an older revision than the channel's.
    toggle(&app, true, 0).await?;
    assert_eq!(
        sandboxes.open(&app, &job, &json!({}), 0, &backend).await,
        Outcome::Refused("stale_sandbox")
    );
    assert!(backend.starts.lock().unwrap().is_empty());

    // A VM that fails to start leaves no sandbox and shows no host detail.
    backend.fail.store(true, Ordering::SeqCst);
    let failed = sandboxes.open(&app, &job, &json!({}), 1, &backend).await;
    assert_eq!(failed, Outcome::Failed);
    assert!(!failed.to_json().to_string().contains("/srv"));
    assert_eq!(sandboxes.get(job.id).await, None);
    // Trying again starts on another new disk.
    backend.fail.store(false, Ordering::SeqCst);
    let retried = opened(sandboxes.open(&app, &job, &json!({}), 1, &backend).await);
    let starts = backend.starts.lock().unwrap().clone();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].disk, retried.disk);

    // After close, an open that was waiting cannot start a VM nobody stops.
    let slot = sandboxes.slot(job.id);
    sandboxes.close(job.id, &backend).await?;
    assert!(matches!(*slot.lock().await, State::Closed));
    Ok(())
}
