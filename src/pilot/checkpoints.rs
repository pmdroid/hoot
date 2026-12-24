use super::*;
use crate::queue::history;

async fn ask(p: &Pilot, i: u32, text: &str) -> Result<Job> {
    let mut event = question(i, if i.is_multiple_of(2) { "U2" } else { "U1" }, text);
    event.mention = true;
    event.ts = format!("{}.000001", 99 + i);
    assert!(queue::admit(&p.app, &event).await?);
    p.take(Stage::Read).await
}

async fn confirm(p: &Pilot, i: u32) -> Result<()> {
    let text = match i {
        1 => "Plan the rollout".into(),
        2 => "We chose PR 71. I will run the canary.".into(),
        37 => {
            "Correction, PR 72 replaces PR 71. The canary is complete. Audit remains open.".into()
        }
        _ => format!("update-{i}"),
    };
    let read = ask(p, i, &text).await?;
    queue::complete(&p.app, &read, &format!("answer-{i}")).await?;
    let send = p.take(Stage::Send).await?;
    assert!(queue::mark_sending(&p.app, &send).await?);
    queue::confirm(&p.app, &send, &format!("{}.000002", 99 + i)).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn rolling_checkpoint_survives_queue_expiry_and_restart(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let config = Arc::get_mut(&mut p.app.config).unwrap();
    config.threads.days = 31;
    config.threads.turns = 4;
    for i in 1..=30 {
        confirm(&p, i).await?;
    }
    // Simulate two exchanges per day, with the first question 30 days old.
    sqlx::query("UPDATE thread_turns SET received_at=now()-interval '30 days'+(seq/2-1)*interval '12 hours',
        expires_at=now()+interval '1 day'+(seq/2-1)*interval '12 hours'").execute(&p.app.db).await?;
    sqlx::query(
        "UPDATE queue_runs SET expires_at=now()-interval '1 second' WHERE ts<>'129.000001'",
    )
    .execute(&p.app.db)
    .await?;
    queue::cleanup(&p.app).await?;
    let (a, b) = tokio::try_join!(history::claim(&p.app), history::claim(&p.app))?;
    assert_ne!(a.is_some(), b.is_some());
    let stale = a.or(b).unwrap();
    let page = history::read(&p.app, &stale, None, 50, Some(1)).await?;
    sqlx::raw_sql(
        "UPDATE queue_threads SET summary_until=now(); UPDATE queue_runs SET lease_until=now()",
    )
    .execute(&p.app.db)
    .await?;
    let current = history::claim(&p.app).await?.unwrap();
    let first = "U2 at 101.000001 chose PR 71 and owns canary.";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply(first));
    worker::summarize(&p.app, &current).await?;
    history::release(&p.app, &current, false).await?;
    assert!(
        history::publish(&p.app, &stale, &page, page.turns[1].0, 1, b"stale")
            .await
            .is_err()
    );
    assert!(history::claim(&p.app).await?.is_none());
    p.app.db = PgPool::connect_with((*p.app.db.connect_options()).clone()).await?;
    history::prepare(&p.app).await?;
    let early = ask(&p, 31, "Earlier cutoff?").await?;
    for i in 32..=60 {
        confirm(&p, i).await?;
    }
    let current = history::claim(&p.app).await?.unwrap();
    let updated =
        "PR 71 superseded by PR 72. Canary completed. Audit remains open. U1 at 136.000001";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply(updated));
    worker::summarize(&p.app, &current).await?;
    history::release(&p.app, &current, false).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_documents")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    {
        let calls = p.providers.prompts.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|c| c.get("tools").is_none()));
        assert!(calls[0].to_string().contains("We chose PR 71"));
        let rolling = calls[1].to_string();
        assert!(rolling.contains(first) && rolling.contains("Correction"));
        assert!(!rolling.contains("We chose PR 71"));
    }
    let old = history::read(&p.app, &early, None, 50, Some(1)).await?;
    assert!(
        old.checkpoint.is_none()
            && old
                .turns
                .iter()
                .all(|(_, t)| !t.question.contains("Correction"))
    );
    *p.slack.thread_page.lock().unwrap() = Some(json!({"messages":[]}));
    let job = ask(&p, 61, "Which PR?").await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("PR 72"));
    worker::process(&p.app, &job).await?;
    {
        let calls = p.providers.prompts.lock().unwrap();
        let request = calls.last().unwrap();
        assert!(request.to_string().len() <= p.app.config.limits.run().bytes);

        // Measure the checkpoint and recent turns separately from the system
        // instructions and tool definitions, which don't grow with the thread.
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        let history = serde_json::to_string(&messages[1..messages.len() - 1])?;
        assert!(history.len() < 4096, "history took {} bytes", history.len());
        assert!(history.contains(updated) && history.contains("Plan the rollout"));
        assert_eq!(history.matches("answer-").count(), 4);
        for i in 57..=60 {
            assert!(history.contains(&format!("answer-{i}")));
        }
    }
    let mut foreign = question(62, "U2", "another thread");
    foreign.root = foreign.ts.clone();
    foreign.mention = true;
    assert!(queue::admit(&p.app, &foreign).await?);
    let send = p.take(Stage::Send).await?;
    let other = p.take(Stage::Read).await?;
    let isolated = history::read(&p.app, &other, None, 50, Some(1)).await?;
    assert!(isolated.turns.is_empty() && isolated.checkpoint.is_none());
    history::forget(&p.app, &early).await?;
    assert!(queue::live_workspace(&p.app, &send).await.is_err());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn rejected_checkpoint_keeps_recent_pairs_without_rebilling(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    Arc::get_mut(&mut p.app.config).unwrap().threads.turns = 2;
    for i in 1..=5 {
        confirm(&p, i).await?;
    }
    let current = history::claim(&p.app).await?.unwrap();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("<think>private"));
    assert!(worker::summarize(&p.app, &current).await.is_err());
    assert!(worker::summarize(&p.app, &current).await.is_err());
    assert_eq!(p.providers.prompts.lock().unwrap().len(), 1);
    history::release(&p.app, &current, false).await?;
    *p.slack.thread_page.lock().unwrap() = Some(
        json!({"messages":[{"ts":"104.000001","thread_ts":"100.000001","user":"U1","text":"update-5"}]}),
    );
    let job = ask(&p, 6, "Continue?").await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Latest only"));
    worker::process(&p.app, &job).await?;
    let prompt = p
        .providers
        .prompts
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(
        prompt.contains("missing_history")
            && prompt.contains("answer-5")
            && prompt.contains("answer-4")
    );
    assert_eq!(prompt.matches("update-5").count(), 1);
    assert!(!prompt.contains("answer-3") && !prompt.contains("<think>"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn smart_and_investigation_accept_the_same_long_unicode_question(db: PgPool) -> Result<()> {
    let mut p = Pilot::fresh(db).await?;
    Arc::get_mut(&mut p.app.config)
        .unwrap()
        .limits
        .message_bytes = 40000;
    sqlx::query("UPDATE channel_settings SET reply_mode='smart'")
        .execute(&p.app.db)
        .await?;
    let text = "🦉".repeat(10000);
    let mut event = question(1, "U2", &text);
    event.mention = false;
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([smart_reply("ANSWER"), smart_reply("Confirmed")]);
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    let calls = p.providers.prompts.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].get("tools").is_none());
    for call in &*calls {
        let body = call.to_string();
        assert_eq!(body.matches(&text).count(), 1);
        assert!(body.len() <= p.app.config.limits.run().bytes);
    }
    Ok(())
}
