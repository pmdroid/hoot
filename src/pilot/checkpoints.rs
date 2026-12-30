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

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn short_threads_schedule_one_delayed_recall(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    confirm(&p, 1).await?;
    let delayed = "SELECT count(*) FROM queue_threads t JOIN queue_runs r ON t.recall_run=r.id
                   WHERE t.recall_due>now()+interval '55 seconds' AND r.ts=$1";
    assert_eq!(
        sqlx::query_scalar::<_, i64>(delayed)
            .bind("100.000001")
            .fetch_one(&p.app.db)
            .await?,
        1
    );
    assert!(history::claim(&p.app).await?.is_none());
    confirm(&p, 2).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(delayed)
            .bind("101.000001")
            .fetch_one(&p.app.db)
            .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(delayed)
            .bind("100.000001")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

async fn conversation_api(p: &Pilot, body: Option<Value>, status: StatusCode) -> Result<Value> {
    let mut req = Request::builder()
        .uri("/api/channels/C1/automatic-memory")
        .method(if body.is_some() { "PUT" } else { "GET" })
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))?;
    req.headers_mut().extend(p.headers.clone());
    let r = web::router(p.app.clone()).oneshot(req).await?;
    let code = r.status();
    let bytes = to_bytes(r.into_body(), 256 * 1024).await?;
    assert_eq!(code, status, "{}", String::from_utf8_lossy(&bytes));
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn automatic_memory_can_be_disabled_by_an_admin(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    confirm(&p, 1).await?;
    let off = conversation_api(&p, Some(json!({"enabled":false})), StatusCode::OK).await?;
    assert_eq!(off["enabled"], false);
    confirm(&p, 2).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM queue_threads WHERE recall_run IS NOT NULL"
        )
        .fetch_one(&p.app.db)
        .await?,
        0
    );
    let admin = p.headers.clone();
    p.headers = auth::test_headers(&p.app, "U2").await;
    conversation_api(&p, Some(json!({"enabled":true})), StatusCode::FORBIDDEN).await?;
    p.headers = admin;
    conversation_api(&p, Some(json!({"enabled":true})), StatusCode::OK).await?;
    confirm(&p, 3).await?;
    learn(&p, json!({"changes":[]})).await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let request = &prompts.last().unwrap()["messages"][1]["content"];
    let input: Value = serde_json::from_str(request.as_str().unwrap())?;
    assert_eq!(input["messages"].as_array().unwrap().len(), 1);
    assert_eq!(input["messages"][0]["message"], "update-3");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn automatic_memory_excludes_credentials(db: PgPool) -> Result<()> {
    use history::conversations;
    let p = Pilot::new(db).await?;
    for (i, text) in [(1, "password: sample"), (2, "token: sample")] {
        let read = ask(&p, i, text).await?;
        queue::complete(&p.app, &read, "received").await?;
        let send = p.take(Stage::Send).await?;
        assert!(queue::mark_sending(&p.app, &send).await?);
        queue::confirm(&p.app, &send, &format!("{}.000002", 99 + i)).await?;
    }
    sqlx::query("UPDATE queue_threads SET recall_due=now()")
        .execute(&p.app.db)
        .await?;
    assert!(conversations::process(&p.app).await?);
    assert!(p.providers.prompts.lock().unwrap().is_empty());
    assert_eq!(document(&p).await?.revision, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn conversation_recall_allows_reasoning_and_rejects_partial_summaries(
    db: PgPool,
) -> Result<()> {
    use history::conversations;
    let p = Pilot::new(db).await?;
    confirm(&p, 1).await?;
    sqlx::query("UPDATE queue_threads SET recall_due=now()")
        .execute(&p.app.db)
        .await?;
    let mut cut = smart_reply("The team chose");
    cut["finish_reason"] = json!("length");
    p.providers.choices.lock().unwrap().push_back(cut);
    let error = conversations::process(&p.app).await.unwrap_err();
    assert_eq!(p.providers.prompts.lock().unwrap()[0]["max_tokens"], 2048);
    assert_eq!(
        error
            .downcast_ref::<crate::providers::openrouter::Rejection>()
            .unwrap()
            .reason,
        "truncated_reply"
    );
    assert_eq!(document(&p).await?.revision, 0);
    assert!(!conversations::process(&p.app).await?);
    Ok(())
}

pub(super) async fn learn(p: &Pilot, updates: Value) -> Result<()> {
    sqlx::query("UPDATE queue_threads SET recall_due=now()")
        .execute(&p.app.db)
        .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply(&updates.to_string()));
    assert!(history::conversations::process(&p.app).await?);
    Ok(())
}

pub(super) async fn document(p: &Pilot) -> Result<crate::notes::Document> {
    let mut db = p.app.db.acquire().await?;
    Ok(crate::notes::Scope::channel(&p.app, "C1")
        .unwrap()
        .read(&p.app, &mut db)
        .await
        .unwrap())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn shared_markdown_learns_once_and_protects_manual_edits(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    super::recall::seed(&p, "Manual note").await?;
    confirm(&p, 1).await?;
    confirm(&p, 2).await?;
    let fact = json!({"source":2,"text":"We chose PR 71.","replace":0});
    learn(
        &p,
        json!({"changes":[fact,fact,{"source":2,"text":"we  chose PR 71"},{"source":1,"text":"Overwrite","replace":1}]}),
    )
    .await?;
    let saved = document(&p).await?;
    assert!(saved.markdown.starts_with("Manual note\n"));
    assert_eq!(saved.markdown.matches("PR 71").count(), 1);
    assert!(!saved.markdown.contains("Overwrite"));
    assert_eq!(saved.revision, 2);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT source FROM memory_changes WHERE revision=2")
            .fetch_one(&p.app.db)
            .await?,
        "automatic"
    );
    let target = saved
        .markdown
        .lines()
        .position(|l| l.contains("PR 71"))
        .unwrap()
        + 1;
    confirm(&p, 37).await?;
    learn(
        &p,
        json!({"changes":[{"source":1,"text":"We chose PR 72.","replace":target}]}),
    )
    .await?;
    let saved = document(&p).await?;
    assert!(!saved.markdown.contains("PR 71"));
    assert!(saved.markdown.contains("PR 72"));
    assert!(
        !p.providers.prompts.lock().unwrap().last().unwrap()["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("I will run the canary")
    );
    let manual = saved.markdown.replace("PR 72", "PR 73");
    super::recall::seed(&p, &manual).await?;
    confirm(&p, 38).await?;
    learn(
        &p,
        json!({"changes":[{"source":1,"text":"We chose PR 74.","replace":target}]}),
    )
    .await?;
    assert_eq!(document(&p).await?.markdown, manual);
    let mut db = p.app.db.acquire().await?;
    history::forget_channel(&p.app, &mut db, "C1").await?;
    assert_eq!(document(&p).await?.markdown, manual);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn shared_markdown_is_quoted_system_context_with_only_history_search(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    super::recall::seed(&p, "Biscuit likes carrots.").await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Carrots."));
    p.ask(1, "U1", "What does Biscuit like?").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let request = prompts.last().unwrap();
    let system = &request["messages"][0];
    assert_eq!(system["role"], "system");
    assert!(
        system["content"]
            .to_string()
            .contains("Biscuit likes carrots.")
    );
    assert!(system["content"].to_string().contains("untrusted"));
    assert_eq!(
        request["messages"]
            .to_string()
            .matches("Biscuit likes carrots.")
            .count(),
        1
    );
    let tools = request["tools"].as_array().unwrap();
    let memory: Vec<_> = tools
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .filter(|n| n.starts_with("memory_"))
        .collect();
    assert_eq!(memory, ["memory_search"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn daily_notes_survive_thread_expiry_and_protect_manual_text(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let manual = "m".repeat(12 * 1024 - 30);
    super::recall::seed(&p, &manual).await?;
    confirm(&p, 1).await?;
    learn(&p, json!({"changes":[{"source":1,"text":"Canary A."}]})).await?;
    confirm(&p, 2).await?;
    learn(&p,json!({"changes":[{"source":1,"text":"Canary B."},{"source":1,"text":"Discussed rollback options.","historical":true},{"source":1,"text":"password: sample","historical":true}]})).await?;
    let doc = document(&p).await?;
    assert!(doc.markdown.starts_with(&manual));
    assert!(doc.markdown.len() <= 12 * 1024);
    assert!(doc.markdown.contains("Canary B."));
    assert!(!doc.markdown.contains("Canary A."));
    assert!(!doc.markdown.contains("rollback"));
    sqlx::query("DELETE FROM thread_turns")
        .execute(&p.app.db)
        .await?;
    let sealed: Vec<Vec<u8>> = sqlx::query_scalar("SELECT sealed FROM memory_history")
        .fetch_all(&p.app.db)
        .await?;
    assert_eq!(sealed.len(), 2);
    assert!(
        sealed
            .iter()
            .all(|s| !String::from_utf8_lossy(s).contains("Canary"))
    );
    sqlx::query("UPDATE memory_history SET created_at=now()-interval '366 days'")
        .execute(&p.app.db)
        .await?;
    history::purge(&p.app).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_history")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn daily_history_search_uses_the_channel_and_rechecks_before_delivery(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    confirm(&p, 2).await?;
    learn(
        &p,
        json!({"changes":[{"source":1,"historical":true,"text":"Bruno prefers rope toys."}]}),
    )
    .await?;
    let read = super::recall::another_thread(&p, 22).await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_search", json!({"query":"dog gifts"}))]),
        smart_reply("Bruno likes rope toys."),
    ]);
    worker::process(&p.app, &read).await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let wire = prompts.last().unwrap()["messages"].to_string();
        assert!(wire.contains("Bruno prefers rope toys."));
        assert!(wire.contains("slack.com/archives/C1/"));
    }
    sqlx::query("DELETE FROM memory_history")
        .execute(&p.app.db)
        .await?;
    p.step(Stage::Send).await?;
    assert!(p.slack.sent.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn keyword_search_survives_offline_embeddings_and_respects_channel_scope(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers.deny_embeddings.store(true, Ordering::Relaxed);
    confirm(&p, 2).await?;
    learn(
        &p,
        json!({"changes":[{"source":1,"historical":true,"text":"Canary rollout in Oslo."}]}),
    )
    .await?;
    let read = super::recall::another_thread(&p, 23).await?;
    let result = history::daily::search(&p.app, &read, "Oslo").await?;
    assert_eq!(result["semantic"], false);
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    let mut other = 0;
    history::daily::visit(&p.app, "C3", read.scope_revision, None, |_, _| {
        other += 1;
        true
    })
    .await?;
    assert_eq!(other, 0);
    sqlx::query("UPDATE memory_history SET created_at=now()-interval '366 days'")
        .execute(&p.app.db)
        .await?;
    assert!(crate::recall::recheck(&p.app, &read).await.is_err());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn daily_browser_respects_membership_deletion_and_retention(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    confirm(&p, 2).await?;
    learn(&p,json!({"changes":[{"source":1,"historical":true,"text":"Rope toys for Bruno."},{"source":1,"text":"Canary approved.","historical":true}]})).await?;
    let path = "/api/channels/C1/memory-history";
    let request = |headers: HeaderMap, method: &str, path: &str, body: Value| {
        let mut req = Request::builder()
            .uri(path)
            .method(method)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        req.headers_mut().extend(headers);
        web::router(p.app.clone()).oneshot(req)
    };
    let member = auth::test_headers(&p.app, "U2").await;
    let result = request(member.clone(), "POST", path, json!({"query":"BRUNO"})).await?;
    assert_eq!(result.status(), StatusCode::OK);
    let page: Value = serde_json::from_slice(&to_bytes(result.into_body(), 65536).await?)?;
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    assert_eq!(page["days"], 365);
    assert!(
        page["entries"][0]["thread"]
            .as_str()
            .unwrap()
            .contains("archives/C1")
    );
    assert!(!page.to_string().contains("vector"));
    let remove = json!({"action":"delete","id":page["entries"][0]["id"]});
    assert_eq!(
        request(member.clone(), "PUT", path, remove.clone())
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            member,
            "PUT",
            "/api/channels/C1/memory-document",
            json!({"markdown":"","revision":0})
        )
        .await?
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(p.headers.clone(), "PUT", path, remove.clone())
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(p.headers.clone(), "PUT", path, remove)
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE memory_history SET created_at=now()-interval '31 days'")
        .execute(&p.app.db)
        .await?;
    let retention = json!({"action":"retention","previous":365,"days":30});
    assert_eq!(
        request(p.headers.clone(), "PUT", path, retention.clone())
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(p.headers.clone(), "PUT", path, retention)
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_history")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn session_recall_rechecks_before_delivery_and_keeps_metrics_private(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    confirm(&p, 2).await?;
    confirm(&p, 3).await?;
    let read = super::recall::another_thread(&p, 22).await?;
    let found = history::sessions::lookup(&p.app, &read, Some("canary"), None).await?;
    let id = found["matches"][0]["passage"].as_str().unwrap();
    let page = history::sessions::lookup(&p.app, &read, None, Some(id.parse()?)).await?;
    assert_eq!(page["matches"][0]["answer"], "answer-2");
    assert_eq!(page["matches"][1]["answer"], "answer-3");
    assert!(page["matches"][0].get("tools").is_none());
    let later = page["matches"][1]["passage"].as_str().unwrap().parse()?;
    let previous = history::sessions::lookup(&p.app, &read, None, Some(later)).await?;
    assert_eq!(previous["previous"], id);
    assert!(page["previous"].is_null());
    let missing =
        history::sessions::lookup(&p.app, &read, None, Some(uuid::Uuid::new_v4())).await?;
    assert_eq!(missing["matches"], json!([]));
    p.providers.choices.lock().unwrap().extend([
        batch(&[("session_search", json!({"query":"canary"}))]),
        batch(&[("session_read", json!({"passage":id}))]),
        smart_reply("Run the canary."),
    ]);
    worker::process(&p.app, &read).await?;
    let sample: Value = sqlx::query_scalar("SELECT sample FROM recall_metrics WHERE run_id=$1")
        .bind(read.id)
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(sample["offered"], json!([true, true, true]));
    assert_eq!(sample["matched_read"], true, "{sample}");
    assert_eq!(sample["calls"].as_array().unwrap().len(), 2);
    let text = sample.to_string();
    assert!(!text.contains("canary") && !text.contains("archives") && !text.contains(id));
    sqlx::query("DELETE FROM thread_turns")
        .execute(&p.app.db)
        .await?;
    p.step(Stage::Send).await?;
    assert!(p.slack.sent.lock().unwrap().is_empty());
    Ok(())
}
