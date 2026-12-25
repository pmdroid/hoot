//! Implementer jobs against PostgreSQL: admission under races, limits across
//! retries, steering, stop, control binding and restart reconciliation.
use super::*;
use crate::fixtures;
use anyhow::Result;

const ROOT: &str = "100.000001";

fn start(origin: &'static str) -> Start<'static> {
    Start {
        channel: "C1",
        root: ROOT,
        actor: "U2",
        origin,
        model: "anthropic/claude-sonnet",
        task: "Fix the flaky test",
        limits: Limits {
            tool_calls: 3,
            spend_micros: 1_000,
            run_time: Duration::from_secs(600),
        },
        grant: None,
    }
}

fn in_thread(origin: &'static str, root: &'static str) -> Start<'static> {
    Start {
        root,
        ..start(origin)
    }
}

fn control(job: Uuid) -> Control<'static> {
    Control {
        job,
        channel: "C1",
        root: ROOT,
        actor: "U2",
    }
}

fn refused<T: std::fmt::Debug>(result: Result<T, Error>) -> &'static str {
    match result {
        Err(Error::Refused(r)) => r.reason(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

async fn admitted(app: &App, s: &Start<'_>) -> Result<Status> {
    match implementation_start(app, s, DEFAULT_CAPACITY).await? {
        Started::Admitted(status) => Ok(status),
        other => anyhow::bail!("expected a new job, got {other:?}"),
    }
}

async fn claimed(app: &App) -> Result<Lease> {
    claim(app)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no queued job"))
}

async fn state(app: &App, id: Uuid) -> Result<State> {
    Ok(status_by_id(&app.db, app, id, "")
        .await?
        .expect("job exists")
        .state)
}

async fn direction_states(app: &App, id: Uuid) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT event_id, state FROM implementer_directions WHERE job_id=$1 ORDER BY seq",
    )
    .bind(id)
    .fetch_all(&app.db)
    .await?)
}

async fn expire_lease(app: &App, id: Uuid) -> Result<()> {
    sqlx::query(
        "UPDATE implementer_jobs SET lease_until=clock_timestamp() - interval '1 second'
         WHERE id=$1",
    )
    .bind(id)
    .execute(&app.db)
    .await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_same_turn_never_starts_a_second_job_even_after_it_finished(
    db: sqlx::PgPool,
) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    assert_eq!(job.state, State::Queued);
    assert_eq!(
        (job.actor.as_str(), job.channel.as_str(), job.root.as_str()),
        ("U2", "C1", ROOT)
    );
    assert_eq!(job.model, "anthropic/claude-sonnet");
    assert_eq!(job.progress_ts, None);
    assert!(job.deadline > job.created_at + chrono::Duration::seconds(590));

    let again = implementation_start(&app, &start("Ev1"), DEFAULT_CAPACITY).await?;
    assert!(matches!(&again, Started::Duplicate(s) if s.id == job.id && s.state == State::Queued));

    let lease = claimed(&app).await?;
    let Finished::Closed { status, too_late } = finish(&app, &lease, Outcome::Succeeded).await?
    else {
        panic!("no directions, so the job closes");
    };
    assert_eq!((status.state, too_late.len()), (State::Succeeded, 0));

    // A replay after completion returns the finished job, never a new one.
    let replay = implementation_start(&app, &start("Ev1"), DEFAULT_CAPACITY).await?;
    assert!(
        matches!(&replay, Started::Duplicate(s) if s.id == job.id && s.state == State::Succeeded)
    );
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM implementer_jobs")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(jobs, 1);

    // The same turn replayed into another thread or by another person
    // reveals nothing.
    assert_eq!(
        refused(implementation_start(&app, &in_thread("Ev1", "200.000001"), 4).await),
        "wrong_thread"
    );
    let other = Start {
        actor: "U3",
        ..start("Ev1")
    };
    assert_eq!(
        refused(implementation_start(&app, &other, 4).await),
        "not_requester"
    );

    // A new turn in the now free thread starts a new job.
    let next = admitted(&app, &start("Ev2")).await?;
    assert_ne!(next.id, job.id);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_busy_thread_returns_its_active_job(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    let second = implementation_start(&app, &start("Ev2"), DEFAULT_CAPACITY).await?;
    assert!(matches!(&second, Started::Busy(s) if s.id == job.id));

    // Still busy while it works.
    let _lease = claimed(&app).await?;
    let third = implementation_start(&app, &start("Ev3"), DEFAULT_CAPACITY).await?;
    assert!(matches!(&third, Started::Busy(s) if s.id == job.id && s.state == State::Working));

    // Another thread gets its own job, with its own id.
    let other = admitted(&app, &in_thread("Ev4", "200.000001")).await?;
    assert_ne!(other.id, job.id);

    // Malformed starts never reach the database.
    let bad = Start {
        task: "",
        ..start("Ev5")
    };
    assert_eq!(
        refused(implementation_start(&app, &bad, 4).await),
        "invalid_request"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_starts_admit_exactly_one_job(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    // Different turns in one thread, and replays of one turn, at once.
    let origins = ["Ev1", "Ev2", "Ev3", "Ev4", "Ev1", "Ev1", "Ev2", "Ev5"];
    let starts = origins.map(|origin| {
        let app = app.clone();
        tokio::spawn(async move { implementation_start(&app, &start(origin), 4).await })
    });
    let mut admitted = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    for started in futures_util::future::join_all(starts).await {
        let started = started?.map_err(|e| anyhow::anyhow!("{e}"))?;
        ids.insert(started.status().id);
        if let Started::Admitted(s) = started {
            admitted.push(s.id);
        }
    }
    assert_eq!(admitted.len(), 1, "exactly one start creates a job");
    assert_eq!(ids.len(), 1, "every start sees the same job");

    // Concurrent starts in many threads never pass the capacity together.
    let roots = ["301.1", "302.1", "303.1", "304.1", "305.1", "306.1"];
    let origins = ["Ew1", "Ew2", "Ew3", "Ew4", "Ew5", "Ew6"];
    let starts = roots.iter().zip(origins).map(|(&root, origin)| {
        let app = app.clone();
        tokio::spawn(async move { implementation_start(&app, &in_thread(origin, root), 4).await })
    });
    let results = futures_util::future::join_all(starts).await;
    let new = results
        .iter()
        .filter(|r| matches!(r, Ok(Ok(Started::Admitted(_)))))
        .count();
    let full = results
        .iter()
        .filter(|r| matches!(r, Ok(Err(Error::Refused(Refusal::QueueFull)))))
        .count();
    assert_eq!((new, full), (3, 3), "one slot was already taken");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn limits_and_usage_survive_retries(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    let lease = claimed(&app).await?;
    assert_eq!((lease.id, lease.attempts), (job.id, 1));
    assert_eq!(lease.model, "anthropic/claude-sonnet");
    tool_call(&app, &lease).await?;
    let used = spend(&app, &lease, 400).await?;
    assert_eq!(
        used,
        Usage {
            tool_calls: 1,
            max_tool_calls: 3,
            spend_micros: 400,
            max_spend_micros: 1_000
        }
    );
    retry(&app, &lease).await?;
    assert_eq!(state(&app, job.id).await?, State::Queued);
    // The old lease is fenced.
    assert!(!renew(&app, &lease).await?);
    assert_eq!(refused(tool_call(&app, &lease).await), "lease_lost");
    drop(lease);

    // A replayed start with other limits changes nothing.
    let replay = Start {
        limits: Limits {
            tool_calls: 100,
            spend_micros: 9_000_000,
            run_time: Duration::from_secs(3_600),
        },
        ..start("Ev1")
    };
    let again = implementation_start(&app, &replay, 4).await?;
    assert!(matches!(again, Started::Duplicate(_)));

    let lease = claimed(&app).await?;
    assert_eq!((lease.id, lease.attempts), (job.id, 2));
    assert_eq!(lease.deadline, job.deadline, "the deadline is absolute");
    let now = status_by_id(&app.db, &app, job.id, "").await?.unwrap();
    assert_eq!(
        (
            now.tool_calls,
            now.max_tool_calls,
            now.spend_micros,
            now.max_spend_micros
        ),
        (1, 3, 400, 1_000)
    );
    tool_call(&app, &lease).await?;
    let used = tool_call(&app, &lease).await?;
    assert!(!used.calls_left());
    assert_eq!(refused(tool_call(&app, &lease).await), "tool_call_limit");
    let used = spend(&app, &lease, 700).await?;
    assert_eq!(used.spend_micros, 1_100, "spent money is always recorded");
    assert!(!used.spend_left());

    // Past the deadline no tool call runs and the lease cannot be renewed.
    sqlx::query("UPDATE implementer_jobs SET deadline=clock_timestamp() WHERE id=$1")
        .bind(job.id)
        .execute(&app.db)
        .await?;
    assert!(!renew(&app, &lease).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_queued_job_past_its_deadline_expires_instead_of_running(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    implementation_steer(&app, &control(job.id), "Es1", "use v2").await?;
    sqlx::query("UPDATE implementer_jobs SET deadline=clock_timestamp() WHERE id=$1")
        .bind(job.id)
        .execute(&app.db)
        .await?;
    assert!(claim(&app).await?.is_none());
    assert_eq!(state(&app, job.id).await?, State::Expired);
    assert_eq!(
        direction_states(&app, job.id).await?,
        vec![("Es1".into(), "too_late".into())]
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn steering_is_ordered_deduplicated_and_applied_exactly_once(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    let c = control(job.id);

    // Directions sent while queued wait for the first turn.
    let first = implementation_steer(&app, &c, "Es1", "  use the v2 API ").await?;
    assert_eq!(
        (first.state, first.duplicate, first.position),
        (DirectionState::Pending, false, 1)
    );
    let second = implementation_steer(&app, &c, "Es2", "and keep the old flag").await?;
    assert_eq!(second.position, 2);
    assert!(second.seq > first.seq);
    let replay = implementation_steer(&app, &c, "Es1", "  use the v2 API ").await?;
    assert_eq!(
        (replay.seq, replay.duplicate, replay.position),
        (first.seq, true, 1)
    );

    assert_eq!(
        refused(implementation_steer(&app, &c, "Es3", " \n ").await),
        "direction_empty"
    );
    let long = "x".repeat(MAX_DIRECTION_BYTES + 1);
    assert_eq!(
        refused(implementation_steer(&app, &c, "Es4", &long).await),
        "direction_too_long"
    );
    assert_eq!(
        refused(implementation_steer(&app, &c, "", "ok").await),
        "invalid_request"
    );
    let max = "y".repeat(MAX_DIRECTION_BYTES);
    implementation_steer(&app, &c, "Es5", &max).await?;
    assert_eq!(implementation_status(&app, &c).await?.pending, 3);

    let lease = claimed(&app).await?;
    // Two takers at once: each direction goes to exactly one of them.
    let (a, b) = tokio::join!(take_pending(&app, &lease), take_pending(&app, &lease));
    let (a, b) = (
        a.map_err(|e| anyhow::anyhow!("{e}"))?,
        b.map_err(|e| anyhow::anyhow!("{e}"))?,
    );
    let taken = if a.is_empty() {
        b
    } else {
        assert!(b.is_empty());
        a
    };
    assert_eq!(
        taken.iter().map(|d| d.text.as_str()).collect::<Vec<_>>(),
        ["use the v2 API", "and keep the old flag", max.as_str()]
    );
    assert!(taken.iter().all(|d| d.actor == "U2"));
    assert!(take_pending(&app, &lease).await?.is_empty());

    // A redelivered event after it was applied is acknowledged, not queued.
    let late_replay = implementation_steer(&app, &c, "Es2", "and keep the old flag").await?;
    assert_eq!(
        (late_replay.state, late_replay.duplicate),
        (DirectionState::Applied, true)
    );
    assert!(take_pending(&app, &lease).await?.is_empty());

    // Directions that arrive at completion keep the job going.
    implementation_steer(&app, &c, "Es6", "also update the docs").await?;
    let Finished::Continue(more) = finish(&app, &lease, Outcome::Succeeded).await? else {
        panic!("a pending direction must be applied");
    };
    assert_eq!(more.len(), 1);
    assert_eq!(more[0].event_id, "Es6");
    assert_eq!(state(&app, job.id).await?, State::Working);

    // A direction that arrives as the job fails is too late, and returned.
    implementation_steer(&app, &c, "Es7", "one more thing").await?;
    let Finished::Closed { status, too_late } = finish(&app, &lease, Outcome::Failed).await? else {
        panic!("a failed job closes");
    };
    assert_eq!(status.state, State::Failed);
    assert_eq!(too_late.len(), 1);
    assert_eq!(too_late[0].text, "one more thing");
    assert_eq!(status.pending, 0);

    // Nothing more is queued once the job is final.
    assert_eq!(
        refused(implementation_steer(&app, &c, "Es8", "hello?").await),
        "job_finished"
    );
    assert_eq!(
        refused(finish(&app, &lease, Outcome::Succeeded).await),
        "job_finished"
    );
    assert_eq!(
        direction_states(&app, job.id).await?,
        [
            ("Es1", "applied"),
            ("Es2", "applied"),
            ("Es5", "applied"),
            ("Es6", "applied"),
            ("Es7", "too_late"),
        ]
        .map(|(e, s)| (e.to_string(), s.to_string()))
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn late_steering_without_budget_is_reported_too_late(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    let lease = claimed(&app).await?;
    spend(&app, &lease, 1_000).await?;
    implementation_steer(&app, &control(job.id), "Es1", "try again").await?;
    let Finished::Closed { status, too_late } = finish(&app, &lease, Outcome::Succeeded).await?
    else {
        panic!("no budget left, so the job closes");
    };
    assert_eq!(status.state, State::Succeeded);
    assert_eq!(too_late.len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn stop_cancels_queued_and_running_jobs_at_once(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    // Queued.
    let queued = admitted(&app, &start("Ev1")).await?;
    implementation_steer(&app, &control(queued.id), "Es1", "never mind").await?;
    let stopped = implementation_stop(&app, &control(queued.id)).await?;
    assert_eq!((stopped.state, stopped.pending), (State::Stopped, 0));
    assert!(stopped.finished_at.is_some());
    assert_eq!(
        direction_states(&app, queued.id).await?,
        vec![("Es1".into(), "too_late".into())]
    );
    assert!(claim(&app).await?.is_none(), "a stopped job never runs");

    // Running: the state changes, the worker is signalled and fenced.
    let running = admitted(&app, &start("Ev2")).await?;
    let lease = claimed(&app).await?;
    let mut signal = lease.stopped();
    assert!(!*signal.borrow());
    report(&app, &lease, Activity::Blocked, "waiting for approval").await?;
    let blocked = implementation_status(&app, &control(running.id)).await?;
    assert_eq!(
        (blocked.state, blocked.note.as_str()),
        (State::Blocked, "waiting for approval")
    );
    let stopped = implementation_stop(&app, &control(running.id)).await?;
    assert_eq!(stopped.state, State::Stopped);
    tokio::time::timeout(Duration::from_secs(1), signal.wait_for(|s| *s)).await??;
    assert!(!renew(&app, &lease).await?);
    assert_eq!(refused(take_pending(&app, &lease).await), "job_finished");
    assert_eq!(refused(tool_call(&app, &lease).await), "job_finished");
    assert_eq!(
        refused(finish(&app, &lease, Outcome::Succeeded).await),
        "job_finished"
    );
    assert_eq!(state(&app, running.id).await?, State::Stopped);

    // A second stop is stale.
    assert_eq!(
        refused(implementation_stop(&app, &control(running.id)).await),
        "job_finished"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn controls_are_bound_to_the_job_requester_and_thread(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    let elsewhere = admitted(&app, &in_thread("Ev2", "200.000001")).await?;

    let wrong_user = Control {
        actor: "U3",
        ..control(job.id)
    };
    let wrong_thread = Control {
        root: "200.000001",
        ..control(job.id)
    };
    let wrong_channel = Control {
        channel: "C9",
        ..control(job.id)
    };
    // Naming the other thread's job from this thread.
    let wrong_job = control(elsewhere.id);
    let unknown = control(Uuid::new_v4());
    for (c, reason) in [
        (wrong_user, "not_requester"),
        (wrong_thread, "wrong_thread"),
        (wrong_channel, "wrong_thread"),
        (wrong_job, "wrong_thread"),
        (unknown, "unknown_job"),
    ] {
        assert_eq!(refused(implementation_status(&app, &c).await), reason);
        assert_eq!(
            refused(implementation_steer(&app, &c, "Es1", "x").await),
            reason
        );
        assert_eq!(refused(implementation_stop(&app, &c).await), reason);
    }
    assert_eq!(state(&app, job.id).await?, State::Queued);
    assert_eq!(state(&app, elsewhere.id).await?, State::Queued);
    assert!(direction_states(&app, job.id).await?.is_empty());
    assert!(direction_states(&app, elsewhere.id).await?.is_empty());

    // A job of another installation is unknown here.
    let mut other = app.clone();
    let mut config = fixtures::config();
    config.generation = 2;
    other.config = std::sync::Arc::new(config);
    assert_eq!(
        refused(implementation_status(&other, &control(job.id)).await),
        "unknown_job"
    );
    assert_eq!(
        refused(implementation_stop(&other, &control(job.id)).await),
        "unknown_job"
    );

    // A stale control on a finished job cannot reach the thread's next job.
    implementation_stop(&app, &control(job.id)).await?;
    let next = admitted(&app, &start("Ev3")).await?;
    let stale = control(job.id);
    assert_eq!(
        implementation_status(&app, &stale).await?.state,
        State::Stopped
    );
    assert_eq!(
        refused(implementation_steer(&app, &stale, "Es2", "x").await),
        "job_finished"
    );
    assert_eq!(
        refused(implementation_stop(&app, &stale).await),
        "job_finished"
    );
    assert_eq!(state(&app, next.id).await?, State::Queued);
    assert!(direction_states(&app, next.id).await?.is_empty());

    // Controls never touch the chat queue.
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM queue_runs")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(runs, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn controls_work_while_the_queue_is_full(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    implementation_start(&app, &in_thread("Ev2", "200.000001"), 2).await?;
    assert_eq!(
        refused(implementation_start(&app, &in_thread("Ev3", "300.000001"), 2).await),
        "queue_full"
    );
    // The duplicate and busy answers still come back.
    assert!(matches!(
        implementation_start(&app, &start("Ev1"), 2).await?,
        Started::Duplicate(_)
    ));
    assert!(matches!(
        implementation_start(&app, &start("Ev4"), 2).await?,
        Started::Busy(_)
    ));
    let c = control(job.id);
    assert_eq!(implementation_status(&app, &c).await?.state, State::Queued);
    let ack = implementation_steer(&app, &c, "Es1", "smaller change please").await?;
    assert!(!ack.duplicate);
    assert_eq!(implementation_stop(&app, &c).await?.state, State::Stopped);
    // The stop freed a slot.
    admitted_with(&app, &in_thread("Ev3", "300.000001"), 2).await?;
    Ok(())
}

async fn admitted_with(app: &App, s: &Start<'_>, capacity: i64) -> Result<Status> {
    match implementation_start(app, s, capacity).await? {
        Started::Admitted(status) => Ok(status),
        other => anyhow::bail!("expected a new job, got {other:?}"),
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_progress_message_is_recorded_once(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let job = admitted(&app, &start("Ev1")).await?;
    assert!(record_progress_message(&app, job.id, "100.000002").await?);
    assert!(record_progress_message(&app, job.id, "100.000002").await?);
    assert!(!record_progress_message(&app, job.id, "100.000003").await?);
    assert_eq!(
        refused(record_progress_message(&app, job.id, "").await),
        "invalid_request"
    );
    let status = implementation_status(&app, &control(job.id)).await?;
    assert_eq!(status.progress_ts.as_deref(), Some("100.000002"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn restart_interrupts_lost_work_and_keeps_the_queue(db: sqlx::PgPool) -> Result<()> {
    let app = fixtures::app(db).await;
    let lost = admitted(&app, &start("Ev1")).await?;
    let lost_lease = claimed(&app).await?;
    implementation_steer(&app, &control(lost.id), "Es1", "and the docs").await?;
    let late = admitted(&app, &in_thread("Ev2", "200.000001")).await?;
    let late_lease = claimed(&app).await?;
    let live = admitted(&app, &in_thread("Ev3", "300.000001")).await?;
    let live_lease = claimed(&app).await?;
    let queued = admitted(&app, &in_thread("Ev4", "400.000001")).await?;
    assert_eq!(
        (lost_lease.id, late_lease.id, live_lease.id),
        (lost.id, late.id, live.id)
    );

    expire_lease(&app, lost.id).await?;
    sqlx::query(
        "UPDATE implementer_jobs SET lease_until=clock_timestamp() - interval '2 seconds',
            deadline=clock_timestamp() - interval '1 second' WHERE id=$1",
    )
    .bind(late.id)
    .execute(&app.db)
    .await?;

    let reconciled = reconcile(&app).await?;
    assert_eq!(
        reconciled,
        Reconciled {
            interrupted: 1,
            expired: 1
        }
    );
    assert_eq!(state(&app, lost.id).await?, State::Interrupted);
    assert_eq!(state(&app, late.id).await?, State::Expired);
    assert_eq!(state(&app, live.id).await?, State::Working);
    assert_eq!(state(&app, queued.id).await?, State::Queued);
    assert_eq!(
        direction_states(&app, lost.id).await?,
        vec![("Es1".into(), "too_late".into())]
    );
    // Interrupted work is never claimed again, and its old lease is fenced.
    assert_eq!(
        refused(finish(&app, &lost_lease, Outcome::Succeeded).await),
        "job_finished"
    );
    let next = claimed(&app).await?;
    assert_eq!(next.id, queued.id);
    assert!(claim(&app).await?.is_none());
    // A second pass changes nothing.
    assert_eq!(reconcile(&app).await?, Reconciled::default());
    Ok(())
}
