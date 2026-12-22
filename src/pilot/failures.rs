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
        } = worker::investigate(
            &p.app,
            &job,
            tokio::time::Instant::now(),
            p.app.config.limits.resolve(&job.text),
        )
        .instrument(span)
        .await?
        else {
            anyhow::bail!("expected deadline notice")
        };
        queue::complete_turn(&p.app, &job, &text, eligible).await?;
    } else {
        worker::process(&p.app, &job).instrument(span).await?;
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

/// A plugin's own question goes to the requester alone: nothing reaches the
/// shared thread or the model, and the run ends waiting for a new request
/// instead of being reported as a failed investigation.
async fn check_private_question(
    p: &Pilot,
    n: u32,
    question_text: &str,
    expected: &str,
) -> Result<()> {
    let mut event = question(n, "U1", question_text);
    event.mention = true;
    event.root = event.ts.clone();
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    let posts = p.slack.sent.lock().unwrap().len();
    let notices = p.slack.ephemerals.lock().unwrap().len();
    let prompts = p.providers.prompts.lock().unwrap().len();
    let (log, _guard) = telemetry::capture::Capture::start();
    worker::process(&p.app, &job)
        .instrument(telemetry::run_span(&job))
        .await?;
    assert!(queue::claim(&p.app).await?.is_none());
    let ended: bool = sqlx::query_scalar(
        "SELECT stage='cancelled' AND answer IS NULL AND mcp_ticket IS NULL AND NOT handoff_evidence
         FROM queue_runs WHERE id=$1",
    )
    .bind(job.id)
    .fetch_one(&p.app.db)
    .await?;
    assert!(ended);
    assert_eq!(p.slack.sent.lock().unwrap().len(), posts);
    {
        let sent = p.slack.ephemerals.lock().unwrap();
        assert_eq!(sent.len(), notices + 1);
        let (channel, actor, text) = &sent[notices];
        assert_eq!((channel, actor), (&job.channel, &job.actor));
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("PLANTED"));
    }
    // The question was not sent back to the model: only the guide load and
    // the request that proposed the write reached it.
    let wire = p.providers.prompts.lock().unwrap();
    assert_eq!(wire.len(), prompts + 2);
    assert!(
        !wire[prompts..]
            .iter()
            .any(|r| r.to_string().contains(expected))
    );
    assert!(log.named("run.investigate").is_empty());
    log.assert_safe(&["PLANTED", "fixture-secret", "synthetic read failure"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_plugin_question_reaches_only_the_requester(db: PgPool) -> Result<()> {
    let (p, _, _) = super::http::fixture(db).await?;
    // The model never gets to reword the question, so no reply is scripted.
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "http_fixture_choose_team",
        json!({"project":"p1"}),
    )]));
    check_private_question(
        &p,
        1,
        "Create a ticket",
        "Which Queue team should handle this?",
    )
    .await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn classified_investigations(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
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
    *p.providers.next_cost.lock().unwrap() = Some(9.0);
    replies(vec![smart_reply("PLANTED")]);
    check(&p, 5, question, "cost_limit", "cost").await?;
    replies(vec![
        batch(&vec![
            ("sentry_list_issues", json!({"minutes":5}));
            p.app.config.limits.resolve(question).calls + 1
        ]),
        cut.clone(),
    ]);
    check(&p, 6, question, "call_limit", "tool operation budget").await?;
    for n in 1..=3 {
        let mut bad = batch(&[("sentry_list_issues", json!({"minutes":"PLANTED-ARG"}))]);
        bad["message"]["tool_calls"][0]["id"] = json!(format!("invalid-{n}"));
        replies(vec![bad]);
    }
    replies(vec![cut]);
    check(&p, 7, question, "invalid_arguments", "validate").await?;
    assert!(p.providers.reads.lock().unwrap().is_empty());
    p.renderer.fail.store(true, Ordering::Relaxed);
    replies(vec![
        batch(&[
            (
                "artifact_create_html",
                json!({"html":crate::visuals::tests::RULECHECK}),
            ),
            ("artifact_render_png", json!({})),
        ]),
        smart_reply(""),
    ]);
    check(
        &p,
        8,
        "Draw a Rulecheck diagram",
        "renderer_failed",
        "[Load rules]",
    )
    .await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 1);
    p.configure(json!({"provider":"openrouter","model":"other/chat"}))
        .await?;
    check(
        &p,
        9,
        "datadog",
        "connection_missing",
        "connection is missing",
    )
    .await?;
    p.configure(json!({"provider":"openrouter","model":"google/flash"}))
        .await?;
    p.connected().await?;
    // Datadog answers with an empty log page.
    *p.providers.next_result.lock().unwrap() = Some(json!({"data":[],"meta":{"status":"done"}}));
    replies(vec![
        batch(&[(
            "datadog_search_logs",
            json!({"query":"timeout","minutes":30}),
        )]),
        smart_reply("No matching logs."),
    ]);
    check(&p, 10, question, "empty_result", "No matching logs").await?;
    // A host question replaces the model's wording in the thread.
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
async fn failed_logs_are_a_gap_even_when_synthesis_fails(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.fail_logs.store(true, Ordering::Relaxed);
    let cut =
        json!({"finish_reason":"length","message":{"role":"assistant","content":"PLANTED-CUT"}});
    p.providers.choices.lock().unwrap().extend([
        batch(&[("load_skill", json!({"id":"datadog/datadog"}))]),
        batch(&[("datadog_list_monitors", json!({}))]),
        batch(&[(
            "datadog_search_logs",
            json!({"query":"PLANTED-QUERY","minutes":30}),
        )]),
        cut.clone(),
        cut.clone(),
        cut,
    ]);
    check(
        &p,
        1,
        "Investigate Checkout",
        "provider_failed",
        "datadog_list_monitors (2 returned)",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert!((5..=6).contains(&prompts.len()));
    let final_prompt = prompts.last().unwrap();
    assert!(final_prompt.get("tools").is_none());
    let wire = final_prompt["messages"].to_string();
    assert!(wire.contains("Checkout") && wire.contains("datadog_search_logs"));
    assert!(
        !wire.contains(
            include_str!("../../plugins/datadog/SKILL.md")
                .lines()
                .next()
                .unwrap()
        )
    );
    assert!(!wire.contains("PLANTED") && !wire.contains("operation_failed"));
    assert_eq!(p.providers.calls.lock().unwrap().len(), 2);
    let posts = p.slack.sent.lock().unwrap();
    assert!(
        posts[0]
            .3
            .contains("couldn't verify results from datadog_search_logs")
    );
    assert!(!posts[0].3.contains("datadog_search_logs ("));
    Ok(())
}
