//! VMs that nothing in this process looks after any more, or that are still
//! there after their limit, are stopped without waiting for a restart.
use super::*;

const SWEEP: Duration = Duration::from_millis(20);
const GRACE: Duration = Duration::from_millis(200);

async fn until_stopped(app: &App, fake: &Fake, vm: Uuid) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        while fake.holds(vm) || vm_state(app, vm).await? != "stopped" {
            tokio::time::sleep(SWEEP).await;
        }
        anyhow::Ok(())
    })
    .await?
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_failed_stop_is_retried_until_the_guest_is_gone(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    recycle::keep(&app, &fake, SWEEP, GRACE);
    let job = claim(&app, "700.000001").await?;
    let next = claim(&app, "700.000001").await?;
    let session = open(&app, &fake, &job).await.unwrap();
    let vm = session.id();
    fake.unprovable.store(true, Ordering::Relaxed);
    assert!(!session.close().await);
    // The thread stays held for as long as the guest may still run.
    tokio::time::sleep(SWEEP * 5).await;
    assert!(fake.holds(vm));
    assert_eq!(open(&app, &fake, &next).await.err(), Some(Refused::Busy));
    fake.unprovable.store(false, Ordering::Relaxed);
    until_stopped(&app, &fake, vm).await?;
    assert!(open(&app, &fake, &next).await.unwrap().close().await);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_start_cancelled_during_boot_frees_the_thread(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    recycle::keep(&app, &fake, SWEEP, GRACE);
    let job = claim(&app, "701.000001").await?;
    fake.hangs.store(true, Ordering::Relaxed);
    let start = tokio::time::timeout(Duration::from_millis(500), open(&app, &fake, &job)).await;
    assert!(start.is_err());
    let vm: Uuid = sqlx::query_scalar("SELECT vm_id FROM sandbox_vms")
        .fetch_one(&app.db)
        .await?;
    until_stopped(&app, &fake, vm).await?;
    fake.hangs.store(false, Ordering::Relaxed);
    assert!(open(&app, &fake, &job).await.unwrap().close().await);
    Ok(())
}

/// The owner checks its limit between guest calls. One that is stuck cannot,
/// so the limit must hold without it.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_vm_past_its_limit_stops_even_if_its_owner_is_stuck(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    recycle::keep(&app, &fake, SWEEP, GRACE);
    let timing = Timing {
        lifetime: Duration::from_millis(1500),
        ..TIMING
    };
    let job = claim(&app, "702.000001").await?;
    let mut stuck = open_with(&app, &fake, &job, timing).await.unwrap();
    let healthy = claim(&app, "703.000001").await?;
    let healthy = open(&app, &fake, &healthy).await.unwrap();
    assert_eq!(vm_state(&app, stuck.id()).await?, "running");
    until_stopped(&app, &fake, stuck.id()).await?;
    // The owner learns that its time is up, and nothing else was touched.
    assert_eq!(stuck.check().await, Err(Ended::Deadline));
    assert!(fake.holds(healthy.id()));
    assert_eq!(vm_state(&app, healthy.id()).await?, "running");
    assert!(healthy.close().await);
    Ok(())
}
