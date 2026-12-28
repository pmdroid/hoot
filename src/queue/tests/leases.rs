use super::*;
use std::time::Duration;

// Override the clock only in this test database, on every connection used
// by either worker. The queue runs the same SQL as it does in production.
pub(super) async fn controlled(pool: PgPool) -> Result<App> {
    let mut app = active(pool).await?;
    sqlx::raw_sql(
        "CREATE TABLE ticks AS SELECT clock_timestamp()+interval '1 minute' AS t;
         CREATE FUNCTION public.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE
            AS 'SELECT t FROM ticks';
         CREATE FUNCTION public.now() RETURNS timestamptz LANGUAGE sql STABLE
            AS 'SELECT t FROM ticks';",
    )
    .execute(&app.db)
    .await?;
    let options = (*app.db.connect_options())
        .clone()
        .options([("search_path", "public,pg_catalog")]);
    app.db = PgPool::connect_with(options).await?;
    assert!(admit(&app, &event("U1", "1.0", "1.0")).await?);
    Ok(app)
}

pub(super) async fn advance(app: &App, seconds: i32) -> Result<()> {
    sqlx::query("UPDATE ticks SET t=t+$1*interval '1 second'")
        .bind(seconds)
        .execute(&app.db)
        .await?;
    Ok(())
}

// Proves why Advanced cannot implement pause/resume by toggling the workspace
// gate alone. Once a separate execution epoch exists, use the real pause and
// resume routes and change the last assertion to require the old lease to stay lost.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn flipping_workspace_gate_alone_revives_old_lease(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    let old = next(&app, Stage::Read).await?;
    for (awake, renewable) in [(false, false), (true, true)] {
        sqlx::query("UPDATE workspace SET active=$1, revision=revision+1 WHERE team_id=$2")
            .bind(awake)
            .bind(&app.config.team_id)
            .execute(&app.db)
            .await?;
        assert_eq!(lease::renew(&app, &old).await?.is_some(), renewable);
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn renewal_stops_at_the_runs_expiry(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    sqlx::query("UPDATE queue_runs SET expires_at=clock_timestamp()+interval '1800 seconds'")
        .execute(&app.db)
        .await?;
    let read = next(&app, Stage::Read).await?;
    let ticks = std::cell::Cell::new(0);
    let work = std::future::pending::<()>();
    let result = lease::run(&app, &read, work, |_| async {
        let n = ticks.get() + 1;
        ticks.set(n);
        assert!(n <= 180);
        let remaining: i32 = sqlx::query_scalar(
            "SELECT extract(epoch FROM lease_until-clock_timestamp())::int FROM queue_runs",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(remaining, 30.min(1810 - 10 * n));
        assert!(claim(&app).await.unwrap().is_none());
        advance(&app, 10).await.unwrap();
    })
    .await;
    assert!(result.is_err());
    assert_eq!(ticks.get(), 180);
    assert!(complete(&app, &read, "late").await.is_err());
    assert!(claim(&app).await?.is_none());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn crash_race_and_delayed_delivery(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    let old = next(&app, Stage::Read).await?;
    advance(&app, 30).await?;
    let (renewed, a, b) = tokio::join!(lease::renew(&app, &old), claim(&app), claim(&app));
    assert!(renewed?.is_none());
    // SKIP LOCKED may skip the row while a delayed renewal checks it.
    let a = a?;
    let b = b?;
    assert!(!(a.is_some() && b.is_some()));
    let current = match a.or(b) {
        Some(job) => job,
        None => next(&app, Stage::Read).await?,
    };
    assert_ne!(old.token, current.token);
    assert!(lease::renew(&app, &old).await?.is_none());
    complete(&app, &current, "ready").await?;
    assert!(lease::renew(&app, &current).await?.is_none());
    let send = next(&app, Stage::Send).await?;
    advance(&app, 30).await?;
    let fresh = next(&app, Stage::Send).await?;
    assert!(
        dispatch(&app, &send, async { panic!("obsolete post") })
            .await
            .is_err()
    );
    assert!(mark_sending(&app, &fresh).await?);
    assert!(lease::renew(&app, &fresh).await?.is_none());
    advance(&app, 30).await?;
    let recovery = next(&app, Stage::Reconcile).await?;
    assert!(
        dispatch(&app, &recovery, async { panic!("duplicate post") })
            .await
            .is_err()
    );
    assert!(confirm_echo(&app, "T1", 1, "C1", "1.0", old.id, "2.0").await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn cancel_revoke_and_expire(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    let job = next(&app, Stage::Read).await?;
    let mut wrong = job.clone();
    wrong.generation += 1;
    assert!(lease::renew(&app, &wrong).await?.is_none());
    wrong = job.clone();
    wrong.scope_revision += 1;
    assert!(lease::renew(&app, &wrong).await?.is_none());
    cancel(&app, &job).await?;
    assert!(lease::renew(&app, &job).await?.is_none());
    assert!(admit(&app, &event("U1", "2.0", "2.0")).await?);
    let job = next(&app, Stage::Read).await?;
    sqlx::query("UPDATE queue_runs SET expires_at=clock_timestamp()+interval '4 seconds'")
        .execute(&app.db)
        .await?;
    assert_eq!(lease::renew(&app, &job).await?, Some(4.0));
    sqlx::query("UPDATE workspace SET active=false")
        .execute(&app.db)
        .await?;
    assert!(lease::renew(&app, &job).await?.is_none());
    advance(&app, 4).await?;
    assert!(complete(&app, &job, "expired").await.is_err());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn database_interruption(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    let job = next(&app, Stage::Read).await?;
    assert_eq!(job.attempts, 1);
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let started = tokio::sync::Notify::new();
    let work = async {
        started.notify_one();
        std::future::pending::<()>().await
    };
    let result = lease::run(&app, &job, work, |_| async {
        started.notified().await;
        app.db.close().await;
    })
    .await;
    assert!(result.is_err());
    assert_eq!(log.named("queue.lease")[0]["reason"], "renew_database");
    log.assert_safe(&[&job.text, &job.token.to_string()]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn drain_finishes_live_delivery_without_claiming_more(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    let read = next(&app, Stage::Read).await?;
    complete(&app, &read, "ready").await?;
    // Hold receipt sequencing until the worker has crossed the send marker.
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT 1 FROM queue_threads FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    let (stop, rx) = tokio::sync::watch::channel(());
    let run = crate::worker::run(app.clone(), rx);
    let signal = async {
        while !sqlx::query_scalar::<_, bool>("SELECT stage='reconcile' FROM queue_runs WHERE id=$1")
            .bind(read.id)
            .fetch_one(&app.db)
            .await?
        {}
        assert!(admit(&app, &event("U1", "2.0", "2.0")).await?);
        drop(stop);
        tx.rollback().await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let ((), result) = tokio::join!(run, signal);
        result
    })
    .await??;
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT stage='sent' FROM queue_runs WHERE id=$1")
            .bind(read.id)
            .fetch_one(&app.db)
            .await?
    );
    assert_eq!(next(&app, Stage::Read).await?.attempts, 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn reclaim_cannot_consume_a_confirmation_twice(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    let proposal = next(&app, Stage::Read).await?;
    sqlx::query("UPDATE queue_runs SET proposal='{}',proposal_until=clock_timestamp()+interval '10 minutes'")
        .execute(&app.db).await?;
    answer(&app, &proposal, "preview", "1.1").await?;
    assert!(admit(&app, &event("U1", "2.0", "1.0")).await?);
    let stale = next(&app, Stage::Read).await?;
    advance(&app, 30).await?;
    assert!(consume_proposal(&app, &stale, proposal.id).await?.is_none());
    let owner = next(&app, Stage::Read).await?;
    assert!(consume_proposal(&app, &owner, proposal.id).await?.is_some());
    // Simulate a crash after a provider may have accepted the write.
    advance(&app, 30).await?;
    assert!(claim(&app).await?.is_none());
    edits::sweep(&app).await?;
    let replacement = next(&app, Stage::Send).await?;
    assert_eq!(replacement.edit_of, Some(proposal.id));
    assert!(
        consume_proposal(&app, &replacement, proposal.id)
            .await?
            .is_none()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_long_run_finishes_under_the_original_renewed_lease(pool: PgPool) -> Result<()> {
    use crate::{Evidence, agent};
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::Notify;

    let app = controlled(pool).await?;
    let job = next(&app, Stage::Read).await?;
    let limits = crate::limits::Limits {
        calls: 50,
        attempts: 51,
        ..app.config.limits.run()
    };
    let requests = Arc::new(AtomicUsize::new(0));
    let tick = Arc::new(Notify::new());
    let resumed = Arc::new(Notify::new());
    let work = agent::run(
        agent::Input {
            model: &job.model,
            question: "deep dive",
            tools: true,
            history: None,
            coding: None,
            explicit: None,
            limits,
            deadline: tokio::time::Instant::now() + limits.duration,
        },
        None,
        {
            let count = requests.clone();
            let tick = tick.clone();
            let resumed = resumed.clone();
            move |request| {
                let n = count.fetch_add(1, Ordering::Relaxed) + 1;
                let tick = tick.clone();
                let resumed = resumed.clone();
                async move {
                    assert!(request.to_string().len() <= limits.bytes);
                    if n.is_multiple_of(2) {
                        tick.notify_one();
                        resumed.notified().await;
                    }
                    let choice = if n <= 50 {
                        json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{
                            "type":"function","id":format!("r{n}"),"function":{"name":"probe_connection","arguments":json!({"minutes":n}).to_string()}
                        }]}})
                    } else {
                        assert_eq!(n, 51);
                        assert!(request.get("tools").is_none());
                        json!({"finish_reason":"stop","message":{"role":"assistant","content":"complete"}})
                    };
                    Ok(
                        json!({"model":"google/flash","id":"fixture","choices":[choice],"usage":{"prompt_tokens":100,"completion_tokens":10,"cost":0.001}}),
                    )
                }
            }
        },
        |minutes| async move {
            Ok(Evidence {
                minutes,
                from: "start".into(),
                to: "end".into(),
                issues: vec![],
            })
        },
    );
    let answer = lease::run(&app, &job, work, |_| async {
        tick.notified().await;
        advance(&app, 10).await.unwrap();
        assert!(claim(&app).await.unwrap().is_none());
        resumed.notify_one();
    })
    .await??;
    assert_eq!(requests.load(Ordering::Relaxed), 51);
    assert_eq!(answer.notes.evidence.len(), 50);
    complete(&app, &job, &answer.text).await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn decision_just_before_deadline_survives_the_expiry_tick(pool: PgPool) -> Result<()> {
    let app = controlled(pool).await?;
    let proposal = next(&app, Stage::Read).await?;
    sqlx::query("UPDATE queue_runs SET proposal='{}',proposal_until=clock_timestamp()+interval '10 minutes'")
        .execute(&app.db).await?;
    answer(&app, &proposal, "preview", "1.000001").await?;
    advance(&app, 599).await?;
    edits::sweep(&app).await?;
    assert!(admit(&app, &event("U1", "2.0", "1.0")).await?);
    let owner = next(&app, Stage::Read).await?;
    assert!(consume_proposal(&app, &owner, proposal.id).await?.is_some());
    advance(&app, 1).await?;
    edits::sweep(&app).await?;
    assert!(claim(&app).await?.is_none());
    edits::finish(&app, &owner, crate::actions::Outcome::Configured).await?;
    assert_eq!(next(&app, Stage::Send).await?.id, owner.id);
    Ok(())
}
