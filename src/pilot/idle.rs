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
        let worker = worker::run_with(replica, drain, |_| async {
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

/// A second process: its own wake-up state and its own listener connection.
async fn replica(p: &Pilot, db: &PgPool) -> Result<(App, PgPool)> {
    let mut replica = p.app.clone();
    replica.work_ready = Arc::default();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.connect_options()).clone())
        .await?;
    Ok((replica, pool))
}

async fn until(check: impl Fn() -> bool) {
    while !check() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn mention(p: &Pilot, n: u32, text: &str) -> Event {
    let mut q = question(n, "U1", text);
    q.root = q.ts.clone();
    q.mention = true;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("All clear."));
    q
}

fn claims(logs: &Capture) -> Vec<std::collections::BTreeMap<String, String>> {
    logs.named("queue.claim")
        .into_iter()
        .filter(|e| e.contains_key("elapsed_ms"))
        .collect()
}

// A run queued by another process reaches an idle worker through LISTEN
// alone. The worker's idle timer never fires in this test.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_run_queued_by_another_process_wakes_an_idle_worker(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db.clone()).await?;
    let question_text = "Synthetic private checkout question 4280";
    let (replica, pool) = replica(&p, &db).await?;
    let (stop, drain) = watch::channel(());
    let (logs, _guard) = Capture::start();
    let listener = queue::events::listen_on(replica.clone(), pool, drain.clone());
    let (start, idle) = (Notify::new(), Notify::new());
    let worker = async {
        start.notified().await;
        worker::run_with(replica.clone(), drain, |_| {
            idle.notify_one();
            pending()
        })
        .await
    };
    let drive = async {
        until(|| replica.work_ready.listening()).await;
        // Take the claim pass a new listener asks for, then let the worker
        // find the queue empty. Only a notification can wake it after that.
        assert!(replica.work_ready.notified().now_or_never().is_some());
        start.notify_one();
        idle.notified().await;
        assert!(queue::admit(&p.app, &mention(&p, 1, question_text)).await?);
        until(|| !claims(&logs).is_empty()).await;
        stop.send(())?;
        Ok::<_, anyhow::Error>(())
    };
    let ((), (), result) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(listener, worker, drive)
    })
    .await?;
    result?;
    assert!(!replica.work_ready.listening());
    logs.assert_safe(&[question_text]);
    let claims = claims(&logs);
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0]["claim_source"], "notified");
    assert_eq!(logs.named("slack.reaction").len(), 1);
    let listening = logs.named("queue.listen");
    assert_eq!(listening.len(), 1);
    assert_eq!(listening[0]["outcome"], "listening");
    assert_eq!(listening[0]["reason"], "connected");
    Ok(())
}

// A retry or delayed start is claimed when it becomes due, long before the
// slow poll that a listening worker otherwise waits for.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_delayed_run_is_claimed_when_due_while_listening(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db.clone()).await?;
    let (replica, pool) = replica(&p, &db).await?;
    let (stop, drain) = watch::channel(());
    let (logs, _guard) = Capture::start();
    let listener = queue::events::listen_on(replica.clone(), pool, drain.clone());
    let delayed = Notify::new();
    let worker = async {
        delayed.notified().await;
        worker::run_with(replica.clone(), drain, tokio::time::sleep).await
    };
    let drive = async {
        until(|| replica.work_ready.listening()).await;
        assert_eq!(
            queue::events::wait(&replica, None),
            (queue::events::SLOW_POLL, "poll")
        );
        assert!(queue::events::due(&replica).await.is_none());
        assert!(queue::admit(&p.app, &mention(&p, 1, "private")).await?);
        sqlx::query("UPDATE queue_runs SET ready_at=now()+interval '1500 milliseconds'")
            .execute(&db)
            .await?;
        let started = tokio::time::Instant::now();
        let due = queue::events::due(&replica).await.expect("a due time");
        assert!(due > started && due - started <= Duration::from_millis(1600));
        assert_eq!(queue::events::wait(&replica, Some(due)).1, "due");
        delayed.notify_one();
        until(|| !claims(&logs).is_empty()).await;
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(1400),
            "claimed early: {waited:?}"
        );
        assert!(
            waited < queue::events::SLOW_POLL,
            "claimed late: {waited:?}"
        );
        stop.send(())?;
        Ok::<_, anyhow::Error>(())
    };
    let ((), (), result) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(listener, worker, drive)
    })
    .await?;
    result?;
    let claims = claims(&logs);
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0]["claim_source"], "due");
    Ok(())
}

// While the listener is down the workers poll as they did before LISTEN.
// After it reconnects, one claim pass covers the notifications it missed.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_lost_listener_falls_back_to_fast_polling_and_recovers(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db.clone()).await?;
    let (replica, pool) = replica(&p, &db).await?;
    let (stop, drain) = watch::channel(());
    let (logs, _guard) = Capture::start();
    let wake = &replica.work_ready;
    assert_eq!(
        queue::events::wait(&replica, None),
        (queue::events::FAST_POLL, "poll")
    );
    let listener = queue::events::listen_on(replica.clone(), pool, drain);
    let drive = async {
        until(|| wake.listening()).await;
        // The first claim pass after connecting.
        assert!(wake.notified().now_or_never().is_some());
        assert_eq!(
            queue::events::wait(&replica, None),
            (queue::events::SLOW_POLL, "poll")
        );
        // Another workspace's or generation's work does not wake this process.
        for payload in ["T9:1", "T1:2", "T1:1:x", ""] {
            sqlx::query("SELECT pg_notify('hoot_queue',$1)")
                .bind(payload)
                .execute(&db)
                .await?;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(wake.notified().now_or_never().is_none());
        sqlx::query("SELECT pg_notify('hoot_queue','T1:1')")
            .execute(&db)
            .await?;
        tokio::time::timeout(Duration::from_secs(5), wake.notified()).await?;
        let ended: Vec<bool> = sqlx::query_scalar(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
             WHERE datname=current_database() AND pid<>pg_backend_pid() AND query ILIKE 'LISTEN%'",
        )
        .fetch_all(&db)
        .await?;
        assert_eq!(ended, [true]);
        until(|| !wake.listening()).await;
        assert_eq!(
            queue::events::wait(&replica, None),
            (queue::events::FAST_POLL, "poll")
        );
        assert!(wake.notified().now_or_never().is_none());
        // A run whose notification nobody hears, however the reconnect and
        // this admission interleave.
        sqlx::query("ALTER TABLE queue_runs DISABLE TRIGGER hoot_queue_notify")
            .execute(&db)
            .await?;
        assert!(queue::admit(&p.app, &mention(&p, 1, "private")).await?);
        sqlx::query("ALTER TABLE queue_runs ENABLE TRIGGER hoot_queue_notify")
            .execute(&db)
            .await?;
        until(|| logs.named("queue.listen").len() == 3).await;
        assert!(wake.listening());
        assert!(wake.notified().now_or_never().is_some());
        assert!(worker::poll(&replica).await?.is_some());
        stop.send(())?;
        Ok::<_, anyhow::Error>(())
    };
    let ((), result) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(listener, drive)
    })
    .await?;
    result?;
    logs.assert_safe(&["private", "127.0.0.1", "postgres"]);
    let states: Vec<_> = logs
        .named("queue.listen")
        .into_iter()
        .map(|e| (e["outcome"].clone(), e["reason"].clone()))
        .collect();
    let expected = [
        ("listening", "connected"),
        ("polling", "disconnected"),
        ("listening", "reconnected"),
    ]
    .map(|(outcome, reason)| (outcome.to_owned(), reason.to_owned()));
    assert_eq!(states, expected);
    Ok(())
}

// A connection that accepts LISTEN and then delivers nothing, such as one
// through a transaction-pooling proxy, never counts as listening.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_listener_that_hears_nothing_keeps_workers_polling(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db.clone()).await?;
    let (replica, pool) = replica(&p, &db).await?;
    // The probe goes to the test server's own database, not this test's, so
    // its echo never arrives here.
    let mut probes = replica.clone();
    probes.db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;
    let (stop, drain) = watch::channel(());
    let (logs, _guard) = Capture::start();
    let listener = queue::events::listen_on(probes, pool, drain);
    let drive = async {
        until(|| !logs.named("queue.listen").is_empty()).await;
        stop.send(())?;
        Ok::<_, anyhow::Error>(())
    };
    let ((), result) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(listener, drive)
    })
    .await?;
    result?;
    assert!(!replica.work_ready.listening());
    assert_eq!(
        queue::events::wait(&replica, None),
        (queue::events::FAST_POLL, "poll")
    );
    let states = logs.named("queue.listen");
    assert_eq!(states.len(), 1);
    assert_eq!(states[0]["outcome"], "polling");
    assert_eq!(states[0]["reason"], "probe_timeout");
    assert_eq!(states[0]["level"], "WARN");
    Ok(())
}

// Every change that can make work claimable or due is announced with the
// workspace and generation only. Lease heartbeats and rollbacks are silent.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn queue_changes_are_announced_without_content(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db.clone()).await?;
    let app = &p.app;
    let mut listener = sqlx::postgres::PgListener::connect_with(&db).await?;
    listener.listen("hoot_queue").await?;
    // How many notifications the changes since the last call produced. A
    // marker sent afterwards arrives after all of them.
    async fn heard(listener: &mut sqlx::postgres::PgListener, db: &PgPool) -> Result<usize> {
        sqlx::query("SELECT pg_notify('hoot_queue','marker')")
            .execute(db)
            .await?;
        let mut count = 0;
        loop {
            let n = tokio::time::timeout(Duration::from_secs(10), listener.recv()).await??;
            if n.payload() == "marker" {
                return Ok(count);
            }
            assert_eq!(n.payload(), "T1:1");
            count += 1;
        }
    }
    assert_eq!(heard(&mut listener, &db).await?, 0);
    assert!(queue::admit(app, &question(1, "U1", "private question")).await?);
    assert_eq!(heard(&mut listener, &db).await?, 1);
    // The claim admits the speaker, which can unblock a later turn.
    let job = worker::poll(app).await?.expect("claimed");
    assert_eq!(heard(&mut listener, &db).await?, 1);
    sqlx::query("UPDATE queue_runs SET lease_until=lease_until+interval '1 second',token=token")
        .execute(&db)
        .await?;
    assert_eq!(heard(&mut listener, &db).await?, 0);
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE queue_runs SET ready_at=now()")
        .execute(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(heard(&mut listener, &db).await?, 0);
    let schedule = crate::tools::Schedule {
        delay_seconds: Some(900),
        at: None,
        prompt: "private prompt".into(),
    };
    queue::wakes::save(app, &job, uuid::Uuid::new_v4(), &schedule).await?;
    assert_eq!(heard(&mut listener, &db).await?, 1);
    sqlx::query(
        "INSERT INTO queue_plans(id,origin_run_id,team_id,generation,channel,root,scope_revision,
            actor,sealed,expires_at)
         SELECT gen_random_uuid(),id,team_id,generation,channel,root,scope_revision,actor,
            '\\x00',expires_at FROM queue_runs",
    )
    .execute(&db)
    .await?;
    assert_eq!(heard(&mut listener, &db).await?, 1);
    sqlx::query("UPDATE queue_plans SET revision=revision+1")
        .execute(&db)
        .await?;
    assert_eq!(heard(&mut listener, &db).await?, 1);
    sqlx::query("UPDATE queue_plans SET claim_until=now(),updated_at=now()")
        .execute(&db)
        .await?;
    assert_eq!(heard(&mut listener, &db).await?, 0);
    queue::complete(app, &job, "private answer").await?;
    assert_eq!(heard(&mut listener, &db).await?, 1);
    Ok(())
}

// The idle timer follows whichever kind of work becomes due first.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_due_time_covers_leases_delays_wakes_plans_and_proposals(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db.clone()).await?;
    let app = &p.app;
    let ahead = |app: &App| {
        let app = app.clone();
        async move {
            let now = tokio::time::Instant::now();
            queue::events::due(&app)
                .await
                .map(|at| (at - now).as_secs_f64())
        }
    };
    let near = |seconds: Option<f64>, expected: f64| {
        seconds.is_some_and(|s| s > expected - 4.0 && s <= expected + 0.5)
    };
    assert_eq!(ahead(app).await, None);
    assert!(queue::admit(app, &question(1, "U1", "private")).await?);
    // Claimable now: the poll finds it, the timer has nothing to add.
    assert_eq!(ahead(app).await, None);
    let job = worker::poll(app).await?.expect("claimed");
    // A crashed worker's lease is recovered when it expires.
    assert!(near(ahead(app).await, 30.0));
    let schedule = crate::tools::Schedule {
        delay_seconds: Some(20),
        at: None,
        prompt: "Check again".into(),
    };
    queue::wakes::save(app, &job, uuid::Uuid::new_v4(), &schedule).await?;
    assert!(near(ahead(app).await, 20.0));
    sqlx::query(
        "INSERT INTO queue_plans(id,origin_run_id,team_id,generation,channel,root,scope_revision,
            actor,sealed,expires_at,ready_at,created_at)
         SELECT gen_random_uuid(),id,team_id,generation,channel,root,scope_revision,actor,
            '\\x00',expires_at,now()+interval '15 seconds',now()-interval '1 minute'
         FROM queue_runs",
    )
    .execute(&db)
    .await?;
    assert!(near(ahead(app).await, 15.0));
    // A delivered plan has nothing left to send.
    sqlx::query("UPDATE queue_plans SET delivered_revision=revision")
        .execute(&db)
        .await?;
    assert!(near(ahead(app).await, 20.0));
    // A released run with a retry delay.
    sqlx::query(
        "UPDATE queue_runs SET token=NULL,lease_until=NULL,ready_at=now()+interval '10 seconds'",
    )
    .execute(&db)
    .await?;
    assert!(near(ahead(app).await, 10.0));
    // A delivered proposal expires on its own deadline.
    sqlx::query(
        "UPDATE queue_runs SET stage='sent',answer='',reply_ts='101.000001',reply_seq=1,
            proposal='{}',proposal_until=now()+interval '5 seconds'",
    )
    .execute(&db)
    .await?;
    assert!(near(ahead(app).await, 5.0));
    // Nothing in the future is left once the wake and the deadline are gone.
    sqlx::query("DELETE FROM thread_wakes").execute(&db).await?;
    sqlx::query("UPDATE queue_runs SET proposal_until=now()-interval '1 second'")
        .execute(&db)
        .await?;
    assert_eq!(ahead(app).await, None);
    Ok(())
}
