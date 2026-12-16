use super::*;
use crate::telemetry::capture::Capture;
use futures_util::FutureExt;
use std::{
    future::{pending, ready},
    time::Duration,
};
use tokio::sync::{Notify, watch};

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn idle_claim_and_reaction(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    let question_text = "Synthetic private checkout question 16574";
    let measure = std::env::var_os("HOOT_MEASURE_IDLE").is_some();
    for baseline in [false, true] {
        if baseline && !measure {
            break;
        }
        let mut replica = p.app.clone();
        if baseline {
            replica.work_ready = Arc::default();
        }
        let (stop, drain) = watch::channel(());
        let waiting = Notify::new();
        let worker = worker::run_with(replica, drain, || async {
            waiting.notify_one();
            if measure {
                tokio::time::sleep(Duration::from_millis(400)).await;
            } else {
                pending().await
            }
        });
        let (logs, _guard) = Capture::start();
        let drive = async {
            waiting.notified().await;
            for i in 0..if measure { 20 } else { 1 } {
                let mut q = question(i + 1 + 20 * u32::from(baseline), "U1", question_text);
                q.root = q.ts.clone();
                q.mention = true;
                p.providers
                    .choices
                    .lock()
                    .unwrap()
                    .push_back(smart_reply("All clear."));
                if measure {
                    tokio::time::sleep(Duration::from_millis(20 * i as u64)).await;
                }
                assert!(queue::admit(&p.app, &q).await?);
                waiting.notified().await;
            }
            stop.send(())?;
            Ok::<_, anyhow::Error>(())
        };
        let ((), result) = tokio::time::timeout(Duration::from_secs(60), async {
            tokio::join!(worker, drive)
        })
        .await?;
        result?;
        logs.assert_safe(&[question_text]);
        let admissions = logs.named("slack.admission");
        let claims: Vec<_> = logs
            .named("queue.claim")
            .into_iter()
            .filter(|e| e.contains_key("elapsed_ms"))
            .collect();
        let reactions = logs.named("slack.reaction");
        assert_eq!(claims.len(), admissions.len());
        assert_eq!(reactions.len(), admissions.len());
        for (i, a) in admissions.iter().enumerate() {
            assert_eq!(claims[i]["span.run_id"], a["run_id"]);
            assert_eq!(reactions[i]["span.run_id"], a["run_id"]);
            assert_eq!(claims[i]["delay_ms"], "0");
            assert_eq!(reactions[i]["outcome"], "added");
            assert!(reactions[i].contains_key("api_ms"));
            if !measure {
                assert_eq!(claims[i]["claim_source"], "notified");
            }
        }
        if measure {
            for (name, events) in [("claim", claims), ("reaction", reactions)] {
                let mut times: Vec<i64> = events
                    .iter()
                    .map(|e| e["elapsed_ms"].parse().unwrap())
                    .collect();
                times.sort();
                println!(
                    "baseline={baseline} {name} p50={} p95={} ms {times:?}",
                    times[9], times[18]
                );
            }
        }
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn permits_and_leases(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    let app = &p.app;
    let (stop, mut drain) = watch::channel(());
    let q = question(1, "U1", "private");
    assert!(worker::poll(app).await?.is_none());
    assert!(queue::admit(app, &q).await?);
    assert_eq!(
        worker::idle(app, &mut drain, pending()).now_or_never(),
        Some(Some("notified"))
    );
    assert!(!queue::admit(app, &q).await?);
    assert!(app.work_ready.notified().now_or_never().is_none());
    sqlx::query("UPDATE queue_runs SET ready_at=now()+interval '1 hour'")
        .execute(&app.db)
        .await?;
    app.work_ready.notify_one();
    assert_eq!(
        worker::idle(app, &mut drain, ready(())).await,
        Some("notified")
    );
    assert!(worker::poll(app).await?.is_none());
    sqlx::query("UPDATE queue_runs SET ready_at=now()")
        .execute(&app.db)
        .await?;
    assert_eq!(worker::idle(app, &mut drain, ready(())).await, Some("poll"));
    let (a, b) = tokio::try_join!(worker::poll(app), worker::poll(app))?;
    assert_ne!(a.is_some(), b.is_some());
    let job = a.or(b).unwrap();
    let schedule = crate::tools::Schedule {
        delay_seconds: Some(900),
        at: None,
        prompt: "Check again".into(),
    };
    queue::wakes::save(app, &job, uuid::Uuid::new_v4(), &schedule).await?;
    sqlx::query("UPDATE thread_wakes SET due_at=now()")
        .execute(&app.db)
        .await?;
    assert_eq!(worker::idle(app, &mut drain, ready(())).await, Some("poll"));
    assert!(worker::poll(app).await?.unwrap().scheduled);
    let mut wait = std::pin::pin!(worker::idle(app, &mut drain, pending()));
    assert!(futures_util::poll!(&mut wait).is_pending());
    stop.send(())?;
    assert_eq!(wait.now_or_never(), Some(None));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn failed_commit_never_wakes(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db.clone()).await?;
    sqlx::raw_sql(
        "CREATE FUNCTION fail_commit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
            PERFORM pg_advisory_xact_lock(4107);
            RAISE EXCEPTION 'rollback';
         END $$;
         CREATE CONSTRAINT TRIGGER rollback_run AFTER INSERT ON queue_runs
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_commit()",
    )
    .execute(&db)
    .await?;
    let mut lock = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(4107)")
        .execute(&mut *lock)
        .await?;
    let q = question(1, "U1", "private");
    let inspect = async {
        while !sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory' AND objid=4107
             AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND NOT granted)"
        ).fetch_one(&db).await? {}
        assert!(p.app.work_ready.notified().now_or_never().is_none());
        assert!(queue::claim(&p.app).await?.is_none());
        lock.rollback().await?;
        Ok::<_, anyhow::Error>(())
    };
    let (result, checked) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(queue::admit(&p.app, &q), inspect)
    })
    .await?;
    checked?;
    assert!(result.is_err());
    assert!(p.app.work_ready.notified().now_or_never().is_none());
    assert!(queue::claim(&p.app).await?.is_none());
    Ok(())
}
