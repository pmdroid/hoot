use super::*;
use crate::telemetry::capture::Capture;
use tracing::Instrument;

const UNAVAILABLE: &str = "could not complete this request";

async fn ask(p: &Pilot, n: u32, actor: &str) -> Result<()> {
    let mut event = question(n, actor, "Any checkout errors?");
    event.mention = true;
    event.root = event.ts.clone();
    assert!(queue::admit(&p.app, &event).await?);
    Ok(())
}

/// The model provider is unavailable for this many whole attempts. One
/// attempt asks three times before it gives up.
fn unavailable(p: &Pilot, attempts: usize) {
    let error = json!({"error":{"code":503,"message":"PLANTED"}});
    (p.providers.choices.lock().unwrap()).extend(vec![error; 3 * attempts]);
}

/// Skip the wait and run the next read attempt.
async fn attempt(p: &Pilot) -> Result<Job> {
    sqlx::query("UPDATE queue_runs SET ready_at=now() WHERE stage='read'")
        .execute(&p.app.db)
        .await?;
    let job = p.take(Stage::Read).await?;
    let read = worker::process(&p.app, &job).instrument(telemetry::run_span(&job));
    crate::providers::retry::BUSY_TRIES.scope(3, read).await?;
    Ok(job)
}

/// Stage, attempts, whether a worker holds the run and whether it waits.
async fn row(p: &Pilot, id: uuid::Uuid) -> Result<(String, i32, bool, bool)> {
    Ok(sqlx::query_as(
        "SELECT stage, attempts, token IS NOT NULL, ready_at > now() FROM queue_runs WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&p.app.db)
    .await?)
}

fn scheduled(log: &Capture) -> Vec<crate::telemetry::capture::Fields> {
    (log.named("queue.retry").into_iter())
        .filter(|e| e["outcome"] == "scheduled")
        .collect()
}

fn quiet(p: &Pilot) -> bool {
    p.slack.sent.lock().unwrap().is_empty() && p.slack.ephemerals.lock().unwrap().is_empty()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_temporary_failure_is_repeated_after_a_wait_and_answered_once(db: PgPool) -> Result<()> {
    let (p, _, requests) = http::fixture(db).await?;
    let (log, _guard) = Capture::start();
    ask(&p, 1, "U1").await?;
    unavailable(&p, 1);
    let first = attempt(&p).await?;

    let retries = scheduled(&log);
    assert_eq!(retries.len(), 1);
    assert_eq!(retries[0]["reason"], "upstream_unavailable");
    assert_eq!(retries[0]["span.run_id"], first.id.to_string());
    // The second claim waits two seconds plus at most a quarter of that.
    let delay: u64 = retries[0]["delay_ms"].parse()?;
    assert!((2000..=2500).contains(&delay), "{delay}");
    assert_eq!(row(&p, first.id).await?, ("read".into(), 1, false, true));
    assert!(queue::claim(&p.app).await?.is_none());
    assert!(quiet(&p));
    assert!(log.named("run.finish").is_empty() && log.named("run.investigate").is_empty());

    p.providers.choices.lock().unwrap().extend([
        batch(&[("http_fixture_detail", json!({"project":"p1","id":"a1"}))]),
        smart_reply("42 timeouts"),
    ]);
    let second = attempt(&p).await?;
    assert_eq!((second.id, second.attempts), (first.id, 2));
    assert!(scheduled(&log).len() == 1 && p.slack.sent.lock().unwrap().is_empty());
    p.step(Stage::Send).await?;
    {
        let posts = p.slack.sent.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].0, first.id);
        assert!(posts[0].3.contains("42 timeouts") && !posts[0].3.contains(UNAVAILABLE));
    }
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(queue::claim(&p.app).await?.is_none());
    assert!(p.slack.ephemerals.lock().unwrap().is_empty());
    log.assert_safe(&["PLANTED", "fixture-secret", "checkout"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn exhausted_attempts_send_exactly_one_notice(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let (log, _guard) = Capture::start();
    ask(&p, 1, "U1").await?;
    unavailable(&p, queue::MAX_ATTEMPTS as usize);
    let mut id = None;
    for n in 1..=queue::MAX_ATTEMPTS {
        let job = attempt(&p).await?;
        assert_eq!(job.attempts, n);
        assert_eq!(*id.get_or_insert(job.id), job.id);
        assert!(quiet(&p));
    }
    let id = id.unwrap();
    assert!(p.providers.choices.lock().unwrap().is_empty());
    // Each wait is longer than the one before. The last attempt has none.
    let delays: Vec<u64> = (scheduled(&log).iter())
        .map(|e| e["delay_ms"].parse().unwrap())
        .collect();
    assert_eq!(delays.len(), queue::MAX_ATTEMPTS as usize - 1);
    assert!(
        delays.windows(2).all(|pair| pair[0] < pair[1]),
        "{delays:?}"
    );

    let (stage, learnable): (String, bool) =
        sqlx::query_as("SELECT stage, handoff_evidence FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!((stage.as_str(), learnable), ("send", false));
    let failed = log.named("run.read");
    assert_eq!(failed.len(), 1);
    assert_eq!(
        (failed[0]["outcome"].as_str(), failed[0]["reason"].as_str()),
        ("failed", "upstream_unavailable")
    );
    assert_eq!(log.named("run.investigate").len(), 1);

    p.step(Stage::Send).await?;
    worker::report_exhausted(&p.app).await;
    assert!(queue::claim(&p.app).await?.is_none());
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].0, id);
    assert!(posts[0].3.contains(UNAVAILABLE));
    assert!(
        posts[0]
            .3
            .ends_with(&format!("Reference: {}", telemetry::reference(id)))
    );
    assert!(!posts[0].3.contains("PLANTED"));
    assert!(p.slack.ephemerals.lock().unwrap().is_empty());
    log.assert_safe(&["PLANTED", "fixture-secret", "checkout"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_denied_or_unverified_requester_gets_no_repeat_and_no_notice(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let (log, _guard) = Capture::start();
    let reasons = |id: uuid::Uuid| -> Vec<String> {
        (log.named("run.finish").iter())
            .filter(|e| e["span.run_id"] == id.to_string() && e["outcome"] == "cancelled")
            .map(|e| e["reason"].clone())
            .collect()
    };
    // Refused access is final, whatever else is failing at the time.
    p.app.policy = Arc::new(Deny(Operation::ModelInput));
    ask(&p, 1, "U2").await?;
    unavailable(&p, 1);
    let denied = attempt(&p).await?;
    assert_eq!(row(&p, denied.id).await?.0, "cancelled");
    assert_eq!(reasons(denied.id), ["authorization_lost"]);
    assert_eq!(p.providers.choices.lock().unwrap().len(), 3);

    // A requester who loses access while the provider is failing is not
    // told about the failure either. This is the last attempt.
    p.app.policy = Arc::new(RevokeAfterSelection {
        after: 3,
        providers: p.providers.clone(),
        operation: Operation::Deliver,
    });
    ask(&p, 2, "U2").await?;
    sqlx::query("UPDATE queue_runs SET attempts=$1 WHERE stage='read'")
        .bind(queue::MAX_ATTEMPTS - 1)
        .execute(&p.app.db)
        .await?;
    let revoked = attempt(&p).await?;
    assert_eq!(p.providers.prompts.lock().unwrap().len(), 3);
    assert_eq!(row(&p, revoked.id).await?.0, "cancelled");
    assert_eq!(reasons(revoked.id), ["upstream_unavailable"]);

    // The same loss of access before another attempt was due.
    p.providers.prompts.lock().unwrap().clear();
    ask(&p, 3, "U2").await?;
    unavailable(&p, 1);
    let first = attempt(&p).await?;
    assert_eq!(row(&p, first.id).await?, ("read".into(), 1, false, true));
    let second = attempt(&p).await?;
    assert_eq!((second.id, second.attempts), (first.id, 2));
    assert_eq!(row(&p, second.id).await?.0, "cancelled");

    assert_eq!(scheduled(&log).len(), 1);
    assert!(
        log.named("run.read")
            .iter()
            .all(|e| e["outcome"] == "cancelled")
    );
    assert!(queue::claim(&p.app).await?.is_none());
    worker::report_exhausted(&p.app).await;
    assert!(quiet(&p));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn an_attempt_that_ran_a_tool_is_reported_not_repeated(db: PgPool) -> Result<()> {
    let (p, _, requests) = http::fixture(db).await?;
    let (log, _guard) = Capture::start();
    ask(&p, 1, "U1").await?;
    // The model asks for one read, then its provider fails.
    (p.providers.choices.lock().unwrap()).push_back(batch(&[(
        "http_fixture_detail",
        json!({"project":"p1","id":"a1"}),
    )]));
    unavailable(&p, 1);
    let job = attempt(&p).await?;
    assert!(job.acted.load(Ordering::Acquire));
    assert!(scheduled(&log).is_empty());
    assert_eq!(row(&p, job.id).await?.0, "send");
    p.step(Stage::Send).await?;
    assert!(queue::claim(&p.app).await?.is_none());
    assert_eq!(requests.lock().unwrap().len(), 1);
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), 1);
    assert!(
        posts[0]
            .3
            .contains(&format!("Reference: {}", telemetry::reference(job.id)))
    );
    Ok(())
}

// Failures outside the model call follow the same rules.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn other_read_errors_are_repeated_reported_or_silent_by_class(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let (log, _guard) = Capture::start();
    let busy = || anyhow::Error::from(sqlx::Error::PoolTimedOut).context("reading the thread");
    let settle = async |n: u32, acted: bool, late: bool, error: anyhow::Error| -> Result<Job> {
        ask(&p, n, "U1").await?;
        let mut job = p.take(Stage::Read).await?;
        job.acted.store(acted, Ordering::Release);
        if late {
            // The attempt used its time: the lease ends with the deadline.
            job.deadline = chrono::Utc::now() + chrono::Duration::seconds(1);
            sqlx::query("UPDATE queue_runs SET lease_until=$1 WHERE id=$2")
                .bind(job.deadline)
                .bind(job.id)
                .execute(&p.app.db)
                .await?;
        }
        worker::recover(&p.app, &job, error)
            .instrument(telemetry::run_span(&job))
            .await?;
        Ok(job)
    };
    let notice = async |job: &Job| -> Result<String> {
        assert_eq!(row(&p, job.id).await?.0, "send");
        p.step(Stage::Send).await?;
        let posts = p.slack.sent.lock().unwrap();
        let (id, .., text) = posts.last().unwrap();
        assert_eq!(*id, job.id);
        assert!(text.ends_with(&format!("Reference: {}", telemetry::reference(job.id))));
        Ok(text.clone())
    };

    // A brief database outage before any tool ran waits for another attempt.
    let waiting = settle(1, false, false, busy()).await?;
    assert_eq!(row(&p, waiting.id).await?, ("read".into(), 1, false, true));
    let retries = scheduled(&log);
    assert_eq!(retries.len(), 1);
    assert_eq!(retries[0]["reason"], "database_pool_timeout");
    sqlx::query("UPDATE queue_runs SET stage='cancelled' WHERE id=$1")
        .bind(waiting.id)
        .execute(&p.app.db)
        .await?;

    // The same outage after a tool ran is reported instead.
    let acted = settle(2, true, false, busy()).await?;
    let text = notice(&acted).await?;
    assert!(text.contains("temporary problem") && text.contains("check before asking again"));

    let elapsed = tokio::time::timeout(std::time::Duration::ZERO, std::future::pending::<()>())
        .await
        .unwrap_err();
    let late = settle(3, false, true, elapsed.into()).await?;
    let text = notice(&late).await?;
    assert!(text.contains("ran out of time") && text.contains("try again"));

    let unknown = settle(4, false, false, anyhow::anyhow!("PLANTED internal detail")).await?;
    let text = notice(&unknown).await?;
    assert!(text.contains("couldn't finish this request") && text.contains("admin"));
    assert!(!text.contains("PLANTED"));

    // A lost lease or scope is never reported.
    let lost = settle(5, false, false, anyhow::anyhow!("read lease or scope lost")).await?;
    assert_eq!(row(&p, lost.id).await?.0, "cancelled");

    assert_eq!(scheduled(&log).len(), 1);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 3);
    let reasons: Vec<_> = (log.named("run.read").iter())
        .map(|e| (e["outcome"].clone(), e["reason"].clone()))
        .collect();
    let expected = [
        ("failed", "database_pool_timeout"),
        ("failed", "read_timeout"),
        ("failed", "error"),
        ("cancelled", "lease_or_scope_lost"),
    ];
    assert_eq!(reasons.len(), expected.len());
    for ((outcome, reason), expected) in reasons.iter().zip(expected) {
        assert_eq!((outcome.as_str(), reason.as_str()), expected);
    }
    assert!(queue::claim(&p.app).await?.is_none());
    assert!(p.slack.ephemerals.lock().unwrap().is_empty());
    log.assert_safe(&["fixture-secret", "checkout"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_read_left_without_attempts_is_reported_once(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let (log, _guard) = Capture::start();
    // Workers stopped during every attempt, so no worker ever settled the run.
    let abandon = |live: bool| {
        sqlx::query(
            "UPDATE queue_runs SET attempts=$1,
                lease_until=now() + CASE WHEN $2 THEN interval '30 seconds' ELSE -interval '1 second' END
             WHERE stage='read'",
        )
        .bind(queue::MAX_ATTEMPTS)
        .bind(live)
        .execute(&p.app.db)
    };
    ask(&p, 1, "U1").await?;
    let job = p.take(Stage::Read).await?;
    // A worker that still holds the last attempt is left alone.
    abandon(true).await?;
    worker::report_exhausted(&p.app).await;
    assert_eq!(
        row(&p, job.id).await?,
        ("read".into(), queue::MAX_ATTEMPTS, true, false)
    );
    abandon(false).await?;
    assert!(queue::claim(&p.app).await?.is_none());
    worker::report_exhausted(&p.app).await;
    assert_eq!(row(&p, job.id).await?.0, "send");
    // The earlier owner lost the run and can no longer finish it.
    assert!(
        queue::complete_turn(&p.app, &job, "stale", true)
            .await
            .is_err()
    );
    worker::report_exhausted(&p.app).await;
    p.step(Stage::Send).await?;
    worker::report_exhausted(&p.app).await;
    assert!(queue::claim(&p.app).await?.is_none());
    {
        let posts = p.slack.sent.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].0, job.id);
        assert!(posts[0].3.contains("after several attempts"));
        assert!(posts[0].3.contains("check before asking again"));
        assert!(
            posts[0]
                .3
                .ends_with(&format!("Reference: {}", telemetry::reference(job.id)))
        );
    }
    assert!(p.providers.prompts.lock().unwrap().is_empty());
    let failed = log.named("run.read");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["reason"], "attempts_exhausted");

    // A requester who can no longer be verified stays without a message.
    p.app.policy = Arc::new(Deny(Operation::Deliver));
    ask(&p, 2, "U2").await?;
    let unverified = p.take(Stage::Read).await?;
    abandon(false).await?;
    worker::report_exhausted(&p.app).await;
    assert_eq!(row(&p, unverified.id).await?.0, "cancelled");
    assert!(queue::claim(&p.app).await?.is_none());
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    assert!(p.slack.ephemerals.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn only_the_owner_of_a_live_read_can_schedule_another_attempt(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let wait = std::time::Duration::from_secs(2);
    ask(&p, 1, "U1").await?;
    let job = p.take(Stage::Read).await?;
    let mut stale = job.clone();
    stale.token = uuid::Uuid::new_v4();
    assert!(!queue::retry_read(&p.app, &stale, wait).await?);
    // A wait that outlives the run is refused, and so is a spent run.
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    assert!(!queue::retry_read(&p.app, &job, day).await?);
    sqlx::query("UPDATE queue_runs SET attempts=$1 WHERE id=$2")
        .bind(queue::MAX_ATTEMPTS)
        .bind(job.id)
        .execute(&p.app.db)
        .await?;
    assert!(!queue::retry_read(&p.app, &job, wait).await?);
    assert_eq!(
        row(&p, job.id).await?,
        ("read".into(), queue::MAX_ATTEMPTS, true, false)
    );
    sqlx::query("UPDATE queue_runs SET attempts=1 WHERE id=$1")
        .bind(job.id)
        .execute(&p.app.db)
        .await?;
    assert!(queue::retry_read(&p.app, &job, wait).await?);
    assert_eq!(row(&p, job.id).await?, ("read".into(), 1, false, true));
    // The lease is gone, so the same owner cannot schedule or finish twice.
    assert!(!queue::retry_read(&p.app, &job, wait).await?);
    assert!(
        queue::complete_turn(&p.app, &job, "stale", true)
            .await
            .is_err()
    );
    assert!(queue::claim(&p.app).await?.is_none());
    Ok(())
}
