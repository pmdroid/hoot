use super::*;
use tracing::Instrument;

pub(super) async fn check(
    p: &Pilot,
    n: u32,
    question_text: &str,
    reason: &str,
    expected: &str,
) -> Result<()> {
    let mut event = question(n, "U1", question_text);
    event.mention = true;
    event.root = event.ts.clone();
    assert!(queue::admit(&p.app, &event).await?);
    if reason == "upstream_unavailable" {
        // Earlier attempts are repeated. The last one reports the failure.
        sqlx::query("UPDATE queue_runs SET attempts=$1 WHERE ts=$2")
            .bind(queue::MAX_ATTEMPTS - 1)
            .bind(&event.ts)
            .execute(&p.app.db)
            .await?;
    }
    let job = p.take(Stage::Read).await?;
    let before = p.slack.sent.lock().unwrap().len();
    let (log, _guard) = telemetry::capture::Capture::start();
    let span = telemetry::run_span(&job);
    if reason == "deadline" {
        let worker::Read::Answer {
            text,
            eligible,
            incomplete: true,
            ..
        } = worker::investigate(
            &p.app,
            &job,
            tokio::time::Instant::now(),
            p.app.config.limits.run(),
        )
        .instrument(span)
        .await?
        else {
            anyhow::bail!("expected deadline notice")
        };
        queue::complete_turn(&p.app, &job, &text, eligible).await?;
    } else {
        let read = worker::process(&p.app, &job).instrument(span);
        crate::providers::retry::BUSY_TRIES.scope(3, read).await?;
    }
    let eligible: bool = sqlx::query_scalar("SELECT handoff_evidence FROM queue_runs WHERE id=$1")
        .bind(job.id)
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(eligible, reason == "empty_result", "{reason}");
    p.step(Stage::Send).await?;
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), before + 1);
    let reply = &posts[before].3;
    assert_eq!(posts[before].0, job.id);
    assert!(reply.contains(expected), "{reason}");
    for forbidden in [
        "PLANTED",
        "synthetic read failure",
        "renderer crashed",
        "test it in Apps",
        "Datadog is down",
    ] {
        assert!(!reply.contains(forbidden));
    }
    if reason != "empty_result" {
        assert!(reply.ends_with(&format!("Reference: {}", telemetry::reference(job.id))));
    }
    let events = log.named("run.investigate");
    assert_eq!(events.len(), 1, "{reason}");
    assert_eq!(events[0]["reason"], reason);
    assert_eq!(events[0]["span.run_id"], job.id.to_string());
    log.assert_safe(&[
        "PLANTED",
        "fixture-secret",
        "synthetic read failure",
        "renderer crashed",
    ]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn classified_investigations(db: PgPool) -> Result<()> {
    let (p, _, requests) = http::fixture(db).await?;
    let replies = |items: Vec<Value>| p.providers.choices.lock().unwrap().extend(items);
    let question = "Investigate PLANTED-QUESTION";
    let cut =
        json!({"finish_reason":"length","message":{"role":"assistant","content":"PLANTED-CUT"}});
    replies(vec![cut.clone(), cut.clone(), cut.clone()]);
    check(&p, 1, question, "incomplete_reply", "incomplete answer").await?;
    replies(vec![json!({"error":{"code":503,"message":"PLANTED"}}); 3]);
    check(
        &p,
        2,
        question,
        "upstream_unavailable",
        "could not complete this request",
    )
    .await?;
    p.providers.deny_chat.store(true, Ordering::Relaxed);
    check(&p, 3, question, "access_denied", "denied").await?;
    p.providers.deny_chat.store(false, Ordering::Relaxed);
    check(&p, 4, question, "deadline", "ran out of time").await?;
    sqlx::query("UPDATE workspace SET question_micros=5000000")
        .execute(&p.app.db)
        .await?;
    *p.providers.next_cost.lock().unwrap() = Some(9.0);
    replies(vec![smart_reply("PLANTED")]);
    check(&p, 5, question, "cost_limit", "cost").await?;
    sqlx::query("UPDATE workspace SET question_turns=1")
        .execute(&p.app.db)
        .await?;
    replies(vec![
        batch(&[("http_fixture_items", json!({"project":"p1"}))]),
        cut.clone(),
    ]);
    check(&p, 6, question, "request_limit", "model request limit").await?;
    sqlx::query("UPDATE workspace SET question_turns=NULL")
        .execute(&p.app.db)
        .await?;
    requests.lock().unwrap().clear();
    for n in 1..=11 {
        let mut bad = batch(&[(
            "http_fixture_detail",
            json!({"project":"p1","id":["PLANTED-ARG"]}),
        )]);
        bad["message"]["tool_calls"][0]["id"] = json!(format!("invalid-{n}"));
        replies(vec![bad]);
    }
    replies(vec![cut]);
    check(&p, 7, question, "invalid_arguments", "validate").await?;
    assert!(requests.lock().unwrap().is_empty());
    *p.providers.next_result.lock().unwrap() = Some(json!({"items":[]}));
    replies(vec![
        batch(&[("http_fixture_items", json!({"project":"p1"}))]),
        smart_reply("No matching issues."),
    ]);
    check(&p, 10, question, "empty_result", "No matching issues").await?;
    replies(vec![
        batch(&[(
            "schedule_thread",
            json!({"prompt":"Check the deploy","at":"PLANTED-TIME"}),
        )]),
        smart_reply("PLANTED"),
    ]);
    check(
        &p,
        12,
        "Remind me later",
        "missing_context",
        "What date, time and time zone",
    )
    .await?;
    replies(vec![smart_reply("")]);
    check(&p, 13, question, "incomplete_reply", "incomplete answer").await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_reply_cut_off_mid_investigation_keeps_its_tools(db: PgPool) -> Result<()> {
    let (p, _, _) = http::fixture(db).await?;
    let cut =
        json!({"finish_reason":"length","message":{"role":"assistant","content":"PLANTED-CUT"}});
    let mut second = batch(&[("http_fixture_detail", json!({"project":"p1","id":"a0"}))]);
    second["message"]["tool_calls"][0]["id"] = json!("second");
    p.providers.choices.lock().unwrap().extend([
        batch(&[("http_fixture_items", json!({"project":"p1"}))]),
        cut,
        second,
        smart_reply("The project is fine."),
    ]);
    let mut event = question(1, "U1", "Investigate the project");
    event.mention = true;
    event.root = event.ts.clone();
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    let prompts = p.providers.prompts.lock().unwrap().clone();
    let retry = &prompts[3];
    assert_eq!(retry["tools"], prompts[2]["tools"]);
    assert_ne!(retry["tool_choice"], "none");
    assert!(retry["max_tokens"].as_u64() >= prompts[2]["max_tokens"].as_u64());
    assert!(!retry.to_string().contains("PLANTED-CUT"));
    assert_eq!(prompts.len(), 5);
    Ok(())
}
