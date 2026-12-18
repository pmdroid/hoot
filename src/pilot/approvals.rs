use super::*;
use crate::queue::edits;
use std::time::Duration;
use uuid::Uuid;

async fn proposal(p: &Pilot, n: u32) -> Result<Uuid> {
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_create_issue",
        json!({"team":"ENG","title":"Confidential title"}),
    )]));
    p.ask(n, "U2", "Create a test issue").await
}

async fn due(p: &Pilot, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE queue_runs SET proposal_until=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&p.app.db)
        .await?;
    Ok(())
}

async fn approve(p: &Pilot, n: u32, id: Uuid) -> Result<Job> {
    let mut event = question(n, "U2", &format!("confirm {id}"));
    event.mention = true;
    event.ts = format!("300.{n:06}");
    assert!(queue::admit(&p.app, &event).await?);
    p.take(Stage::Read).await
}

fn writes(p: &Pilot) -> usize {
    p.providers
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, commit)| *commit)
        .count()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn idle_workers_expire_one_card_without_traffic(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let id = proposal(&p, 1).await?;
    edits::sweep(&p.app).await?;
    assert!(queue::claim(&p.app).await?.is_none());
    due(&p, id).await?;
    let (stop, rx) = tokio::sync::watch::channel(());
    let a = tokio::spawn(worker::run(p.app.clone(), rx.clone()));
    let b = tokio::spawn(worker::run(p.app.clone(), rx));
    tokio::time::timeout(Duration::from_secs(10), async {
        while p.slack.updates.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    stop.send(())?;
    a.await?;
    b.await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM queue_runs r JOIN queue_runs p ON p.id=r.edit_of
        WHERE p.id=$1 AND r.stage='sent' AND r.expires_at=p.expires_at AND r.proposal IS NULL",
    )
    .bind(id)
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(count, 1);
    p.ask(2, "U2", &format!("confirm {id}")).await?;
    assert_eq!(writes(&p), 0);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    let edits = p.slack.updates.lock().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["text"], "Approval expired");
    assert_eq!(edits[0]["ts"], "200.000001");
    assert!(!edits[0].to_string().contains("button"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn interrupted_approval_never_replays_or_expires(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    for (n, status) in [(1, None), (3, Some("succeeded")), (5, Some("failed"))] {
        let id = proposal(&p, n).await?;
        let stale = approve(&p, n + 1, id).await?;
        if status.is_none() {
            let mut replica = p.app.clone();
            replica.tools = crate::registry::load(&p.app, Some(&stale))
                .await?
                .tools
                .clone();
            let result = actions::decide(
                &replica,
                &stale,
                id,
                false,
                tokio::time::Instant::now() + Duration::from_secs(30),
            )
            .await?;
            assert!(matches!(
                result,
                worker::Read::Edit(actions::Outcome::Succeeded { .. })
            ));
        } else {
            assert!(queue::consume_proposal(&p.app, &stale, id).await?.is_some());
            sqlx::query("INSERT INTO plugin_write_receipts(team_id,receipt_id,plugin_id,connection_id,operation,request_digest,status)
                VALUES('T1',$1,'linear','shared','create',repeat('a',64),$2)")
                .bind(id.to_string()).bind(status).execute(&p.app.db).await?;
        }
        due(&p, id).await?;
        edits::sweep(&p.app).await?;
        assert!(queue::claim(&p.app).await?.is_none());
        sqlx::query("UPDATE queue_runs SET attempts=5, lease_until=now() WHERE id=$1")
            .bind(stale.id)
            .execute(&p.app.db)
            .await?;
        tokio::try_join!(edits::sweep(&p.app), edits::sweep(&p.app))?;
        p.step(Stage::Send).await?;
        assert!(edits::update(&p.app, &stale).await.is_err());
        assert!(queue::claim(&p.app).await?.is_none());
        let edits = p.slack.updates.lock().unwrap();
        let last = edits.last().unwrap();
        assert!(last["text"].as_str().unwrap().contains(match status {
            Some("succeeded") => "Change applied",
            Some("failed") => "Could not apply",
            _ => "could not be verified",
        }));
        assert!(!last.to_string().contains("button"));
    }
    assert_eq!(writes(&p), 1);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 3);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn boundary_retry_and_revoked_actor(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let id = proposal(&p, 1).await?;
    let read = approve(&p, 2, id).await?;
    due(&p, id).await?;
    tokio::try_join!(worker::process(&p.app, &read), edits::sweep(&p.app))?;
    p.step(Stage::Send).await?;
    assert_eq!(
        p.slack.updates.lock().unwrap()[0]["text"],
        "Approval expired"
    );
    assert_eq!(writes(&p), 0);

    let id = proposal(&p, 3).await?;
    let read = approve(&p, 4, id).await?;
    worker::process(&p.app, &read).await?;
    p.slack.rate_limit.store(true, Ordering::Relaxed);
    p.step(Stage::Send).await?;
    let delayed: bool = sqlx::query_scalar(
        "SELECT ready_at>now()+interval '80 seconds' FROM queue_runs WHERE id=$1",
    )
    .bind(read.id)
    .fetch_one(&p.app.db)
    .await?;
    assert!(delayed);
    assert!(queue::claim(&p.app).await?.is_none());
    sqlx::query("UPDATE queue_runs SET ready_at=now() WHERE id=$1")
        .bind(read.id)
        .execute(&p.app.db)
        .await?;
    *p.slack.channel_members.lock().unwrap() = Some(vec![]);
    p.step(Stage::Send).await?;
    let edits = p.slack.updates.lock().unwrap();
    let last = edits.last().unwrap();
    assert_eq!(last["text"], "✅ Change applied");
    assert_eq!(last["user"], "U2");
    for secret in ["Confidential", "ENG-42", "U2", "button"] {
        assert!(!last["blocks"].to_string().contains(secret));
    }
    assert_eq!(writes(&p), 1);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn recheck_target_installation_and_grants_before_editing(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    for n in [1, 2, 3] {
        let id = proposal(&p, n).await?;
        due(&p, id).await?;
        edits::sweep(&p.app).await?;
        if n == 1 {
            sqlx::query("UPDATE queue_runs SET edit_ts='201.000001' WHERE edit_of=$1")
                .bind(id)
                .execute(&p.app.db)
                .await?;
        }
        p.slack.removed.store(n == 2, Ordering::Relaxed);
        p.slack.external.store(n == 3, Ordering::Relaxed);
        p.step(Stage::Send).await?;
        p.slack.removed.store(false, Ordering::Relaxed);
        p.slack.external.store(false, Ordering::Relaxed);
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT stage FROM queue_runs WHERE edit_of=$1")
                .bind(id)
                .fetch_one(&p.app.db)
                .await?,
            "cancelled"
        );
    }
    assert!(p.slack.updates.lock().unwrap().is_empty());
    let id = proposal(&p, 4).await?;
    let read = approve(&p, 5, id).await?;
    worker::process(&p.app, &read).await?;
    sqlx::query("UPDATE channel_grants SET approved=false WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    p.step(Stage::Send).await?;
    let edits = p.slack.updates.lock().unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[1]["text"], "✅ Change applied");
    assert!(!edits[1].to_string().contains("Confidential"));
    assert_eq!(writes(&p), 1);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 4);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn approved_result_resumes_rig_privately(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let id = proposal(&p, 1).await?;
    let card: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(id)
        .fetch_one(&p.app.db)
        .await?;
    assert!(card["rig_run"].is_string());
    assert!(card["always"].is_null());
    let j = approve(&p, 2, id).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("The tracker returned ENG-42 after approval."));
    worker::process(&p.app, &j).await?;
    p.step(Stage::Send).await?;
    assert_eq!(writes(&p), 1);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    let last = p.providers.prompts.lock().unwrap().last().unwrap().clone();
    assert!(
        last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool"
                && m["tool_call_id"] == "id_linear_create_issue"
                && m.to_string().contains("ENG-42")),
        "missing tool result"
    );
    assert!(
        p.slack.updates.lock().unwrap().last().unwrap()["blocks"]
            .to_string()
            .contains("tracker returned")
    );
    sqlx::query("UPDATE channel_settings SET reply_mode='smart'")
        .execute(&p.app.db)
        .await?;
    let mut reply = question(3, "U2", "and the link");
    reply.ts = "300.000003".into();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("The issue was ENG-42."));
    assert!(queue::admit(&p.app, &reply).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    assert_eq!(writes(&p), 1);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_approval_exceptions_require_review_and_do_not_widen_grants(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let review = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    let key = "linear/linear_create_issue";
    assert!(
        review["available"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k == key)
    );
    let updated = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":review["version"],"tools":[key]}),
        )
        .await?;
    assert_eq!(updated["tools"], json!([key]));
    let id = proposal(&p, 1).await?;
    assert_eq!(writes(&p), 1);
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NULL FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?
    );
    p.post(
        "/api/channel/actions",
        json!({"channel":"C1","version":updated["version"],"tools":[]}),
    )
    .await?;
    let second = proposal(&p, 2).await?;
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(second)
            .fetch_one(&p.app.db)
            .await?
    );
    assert_eq!(writes(&p), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn admin_can_allow_for_channel_from_private_card(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_create_issue",
        json!({"team":"ENG","title":"Admin test"}),
    )]));
    let id = p.ask(1, "U1", "Create a test issue").await?;
    let (card, ts): (Value, String) =
        sqlx::query_as("SELECT proposal,reply_ts FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(card["always"]["tool"], "linear/linear_create_issue");
    let click = json!({"type":"interactive","envelope_id":"admin","payload":{
       "type":"block_actions","team":{"id":"T1"},"api_app_id":"A1","user":{"id":"U1"},
       "container":{"type":"message","channel_id":"C1","is_ephemeral":true,"message_ts":ts},
       "actions":[{"type":"button","action_id":"hoot_always","block_id":format!("proposal:{id}"),"value":id}]
    }});
    slack::commit(&p.app, &click).await?;
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    assert_eq!(writes(&p), 1);
    slack::commit(&p.app, &click).await?;
    assert!(queue::claim(&p.app).await?.is_none());
    proposal(&p, 3).await?;
    assert_eq!(writes(&p), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_resumes_with_decline(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let id = proposal(&p, 1).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("No issue was created."));
    let mut event = question(2, "U2", &format!("cancel {id}"));
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    assert_eq!(writes(&p), 0);
    let prompts = p.providers.prompts.lock().unwrap();
    assert!(
        prompts.last().unwrap()["messages"]
            .to_string()
            .contains("Declined by requester")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn successive_plugin_writes_get_distinct_private_approvals(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let id = proposal(&p, 1).await?;
    let mut next = batch(&[(
        "linear_create_issue",
        json!({"team":"ENG","title":"Another issue"}),
    )]);
    next["message"]["tool_calls"][0]["id"] = json!("second-write");
    p.providers.choices.lock().unwrap().push_back(next);
    let second = p.ask(2, "U2", &format!("confirm {id}")).await?;
    assert_eq!(writes(&p), 1);
    let card: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(second)
        .fetch_one(&p.app.db)
        .await?;
    assert!(card["rig_run"].is_string());
    assert!(
        p.slack.updates.lock().unwrap().last().unwrap()["blocks"]
            .to_string()
            .contains(&format!("proposal:{second}"))
    );
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Both done."));
    p.ask(3, "U2", &format!("confirm {second}")).await?;
    assert_eq!(writes(&p), 2);
    assert!(
        p.slack.updates.lock().unwrap().last().unwrap()["blocks"]
            .to_string()
            .contains("Both done.")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn rig_saves_notes_for_channel_members(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "submit",
            json!({"fact":"{speaker} uses Gmail for email","topic":"email","replace":0}),
        )]),
    ]);
    let id = p.ask(1, "U2", "Remember that I use Gmail for email").await?;
    let count =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files").fetch_one(&p.app.db);
    assert_eq!(
        p.slack.sent.lock().unwrap()[0].3,
        "Note saved: U2 uses Gmail for email (channel/email.md)."
    );
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NULL FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?
    );
    assert_eq!(count().await?, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_operations WHERE consumed")
            .fetch_one(&p.app.db)
            .await?,
        1
    );
    for (n, actor) in [(4, "U2"), (5, "U1")] {
        let mut event = question(n, actor, "List my emails");
        event.root = event.ts.clone();
        event.mention = true;
        p.providers
            .choices
            .lock()
            .unwrap()
            .push_back(smart_reply("Checking mail"));
        assert!(queue::admit(&p.app, &event).await?);
        p.step(Stage::Read).await?;
        p.step(Stage::Send).await?;
        let prompts = p.providers.prompts.lock().unwrap();
        let messages = prompts.last().unwrap()["messages"].to_string();
        assert!(messages.contains("Gmail"));
    }
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "memory_write",
            json!({
                "title":"Model note",
                "markdown":"Model-authored **Markdown** with [guide](https://example.com/docs)."
            }),
        )]),
        smart_reply("Saved."),
    ]);
    p.ask(7, "U2", "Write a Markdown note").await?;
    assert_eq!(count().await?, 2);
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT proposal IS NULL FROM queue_runs ORDER BY ts DESC LIMIT 1"
        )
        .fetch_one(&p.app.db)
        .await?
    );
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let last = prompts.last().unwrap();
        let result = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .filter_map(|m| serde_json::from_str::<Value>(m["content"].as_str().unwrap()).ok())
            .find(|v| v["document"] == "MEMORY.md" && v["action"] == "create")
            .unwrap();
        assert_eq!(result["status"], "committed");
        assert_eq!(result["saved"], true);
        assert_eq!(result["revision"], 1);
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn direct_note_fallback_and_privacy_rejection(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("I'll always remember that."));
    p.ask(1, "U2", "Remember that I use Gmail for email")
        .await?;
    p.ask(2, "U2", "Remember that my email is a@example.org")
        .await?;
    p.ask(
        3,
        "U2",
        "remember that I send email with Gmail.SendEmail (recipient, subject, body)",
    )
    .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_operations WHERE NOT consumed")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM note_files")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(count, 2);
    let posts = p.slack.sent.lock().unwrap();
    assert!(posts[0].3.contains("Note saved"));
    assert!(posts[1].3.contains("couldn’t save"));
    assert!(posts[2].3.contains("Note saved"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn broken_checkpoint_reports_the_gap_privately(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let id = proposal(&p, 1).await?;
    sqlx::query("UPDATE queue_runs SET proposal=jsonb_set(proposal,'{rig_run}',to_jsonb('invalid'::text)) WHERE id=$1").bind(id).execute(&p.app.db).await?;
    let j = approve(&p, 2, id).await?;
    worker::process(&p.app, &j).await?;
    p.step(Stage::Send).await?;
    assert_eq!(writes(&p), 1);
    let edits = p.slack.updates.lock().unwrap();
    let last = edits.last().unwrap();
    assert_eq!(last["user"], "U2");
    assert!(
        last["blocks"]
            .to_string()
            .contains("approved action ran successfully")
    );
    assert!(
        last["blocks"]
            .to_string()
            .contains("continue after your approval")
    );
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn approval_resume_stops_when_saved_memory_expires(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Noted for this reply."));
    let source = p.ask(1, "U1", "Where does Goembed live?").await?;
    super::recall::seed(&p, source).await?;
    let (section, revision): (Uuid, i64) = sqlx::query_as("SELECT id,revision FROM note_files")
        .fetch_one(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_create_issue",
        json!({"team":"ENG","title":"Confidential title"}),
    )]));
    let id = p.ask(2, "U2", "Create a test issue about Goembed").await?;
    assert!(
        p.providers.prompts.lock().unwrap().iter().any(|prompt| {
            prompt["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| serde_json::from_str::<Value>(m["content"].as_str()?).ok())
                .any(|m| m["document"] == "MEMORY.md"
                    && m["sections"].as_array().is_some_and(|sections| sections.iter().any(|entry| {
                        entry["id"] == json!(section)
                            && entry["revision"] == revision
                            && entry["markdown"].as_str().is_some_and(|text| text.contains("Goembed lives in sample-api."))
                    })))
        }),
        "the paused turn must have received the exact stored section"
    );
    let proposal: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(id)
        .fetch_one(&p.app.db)
        .await?;
    use base64::{Engine, engine::general_purpose::STANDARD};
    let ciphertext = STANDARD.decode(proposal["rig_run"].as_str().unwrap())?;
    let plaintext = crate::visuals::open(&p.app.config, &p.app.config.key_id, id, "rig_run", &ciphertext)?;
    let checkpoint: Value = serde_json::from_slice(&plaintext)?;
    assert_eq!(checkpoint["pins"], json!([[section, revision]]));
    sqlx::query("UPDATE note_files SET expires_at=clock_timestamp()-interval '1 second'")
        .execute(&p.app.db)
        .await?;
    p.providers.prompts.lock().unwrap().clear();
    let job = approve(&p, 3, id).await?;
    worker::process(&p.app, &job).await?;
    p.step(Stage::Send).await?;
    assert_eq!(writes(&p), 1);
    assert!(p.providers.prompts.lock().unwrap().is_empty());
    let edits = p.slack.updates.lock().unwrap();
    let last = edits.last().unwrap();
    assert_eq!(last["user"], "U2");
    assert!(last["blocks"].to_string().contains("Saved context changed"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_note_revisions_and_forget(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let count =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files").fetch_one(&p.app.db);
    for (n, text) in [
        (1, "Remember that checkout uses Redis"),
        (2, "Remember that checkout uses Postgres"),
    ] {
        p.providers
            .choices
            .lock()
            .unwrap()
            .push_back(batch(&[("submit",json!({"topic":"checkout","fact":text.strip_prefix("Remember that ").unwrap(),"replace":n-1}))]));
        p.ask(n, "U2", text).await?;
        let sent = p.slack.sent.lock().unwrap();
        assert!(
            sent.last().unwrap().3.contains("(channel/checkout.md)"),
            "{:?}",
            sent.last()
        );
    }
    assert_eq!(count().await?, 1);
    let rev: i64 = sqlx::query_scalar("SELECT revision FROM note_files")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(rev, 2);
    let mut req = Request::get("/api/memory").body(Body::empty())?;
    *req.headers_mut() = p.headers.clone();
    let res = web::router(p.app.clone()).oneshot(req).await?;
    let page: Value = serde_json::from_slice(&to_bytes(res.into_body(), 65536).await?)?;
    assert_eq!(page["items"][0]["saved_by"], "U2");
    assert_eq!(page["items"][0]["snippet"], "checkout uses Postgres");
    let mut req = Request::get(format!(
        "/api/memory/{}",
        page["items"][0]["id"].as_str().unwrap()
    ))
    .body(Body::empty())?;
    *req.headers_mut() = p.headers.clone();
    let res = web::router(p.app.clone()).oneshot(req).await?;
    let doc: Value = serde_json::from_slice(&to_bytes(res.into_body(), 65536).await?)?;
    assert_eq!(doc["origins"][0]["actor"], "U2");
    assert_eq!(doc["origins"][0]["thread_ts"], "100.000001");
    assert_eq!(doc["origins"][0]["message_ts"], "300.000002");
    assert!(doc["origins"][0]["saved_at"].is_string());
    let text = "Forget that checkout uses Postgres";
    assert!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_revisions")
            .fetch_one(&p.app.db)
            .await?
            > 0
    );
    p.ask(3, "U3", text).await?;
    assert_eq!(count().await?, 1);
    p.ask(4, "U1", text).await?;
    assert_eq!(count().await?, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_revisions")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    let marker: Vec<u8> = sqlx::query_scalar(
        "SELECT path_key FROM note_deletions WHERE forgotten_at IS NOT NULL LIMIT 1",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert!(!marker.windows(b"checkout".len()).any(|w| w == b"checkout"));
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Done."));
    p.ask(5, "U2", "Remember that checkout uses Postgres")
        .await?;
    assert_eq!(count().await?, 1);
    p.ask(6, "U2", text).await?;
    assert_eq!(count().await?, 0);
    let url = "https://linear.app/example/issue/PAS-77";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Done."));
    p.ask(7, "U3", &format!("Release tracker <{url}> remember this"))
        .await?;
    assert_eq!(count().await?, 1);
    p.ask(8, "U2", "forget that link").await?;
    assert_eq!(count().await?, 1);
    p.ask(9, "U3", "forget that link").await?;
    assert_eq!(count().await?, 0);
    let bounded: bool = sqlx::query_scalar(
        "SELECT coalesce(bool_and(expires_at<=received_at+interval '24 hours'),true)
         FROM queue_runs WHERE team_id='T1'",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert!(bounded);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn upgraded_private_note_stays_in_its_original_dm(db: PgPool) -> Result<()> {
    use crate::notes::{File, Scope, Source, Version, crypto};
    let p = Pilot::fresh(db).await?;
    let actor = "U2";
    let dm = |n, actor: &str, channel: &str, text: &str| Event {
        channel: channel.into(),
        ..question(n, actor, text)
    };
    let scope = Scope::Personal {
        sender: actor.into(),
        account: "D1".into(),
    };
    let key = scope.key(&p.app.config).unwrap();
    let now = chrono::Utc::now();
    let source = Source {
        scope: scope.clone(),
        run: Uuid::new_v4(),
        actor: Some(actor.into()),
        grants: vec![],
        team_id: "T1".into(),
        app_id: "A1".into(),
        generation: 1,
        event_micros: None,
        verified_at: now,
        expires_at: now + chrono::Duration::days(1),
    };
    let file = File {
        id: Uuid::new_v4(),
        path: "personal/legacy.md".into(),
        learned_at: now,
        current: Version {
            origins: vec![],
            revision: 1,
            title: "Legacy private".into(),
            markdown: "Legacy private Gmail preference.".into(),
            link: None,
            sources: vec![source],
            updated_at: now,
            expires_at: now + chrono::Duration::days(1),
        },
        history: vec![],
    };
    let row = crypto::Row::seal(&p.app.config, &key, &file).unwrap();
    sqlx::query("INSERT INTO note_scopes(scope) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(&key)
        .execute(&p.app.db)
        .await?;
    // Pre-upgrade row: no path key and no revision rows yet.
    sqlx::query(
        "INSERT INTO note_files(scope,id,revision,expires_at,sealed,durable)
         VALUES ($1,$2,$3,$4,$5,false)",
    )
    .bind(&key)
    .bind(file.id)
    .bind(file.current.revision)
    .bind(file.current.expires_at)
    .bind(&row.sealed)
    .execute(&p.app.db)
    .await?;
    crate::notes::maintenance::rebuild(&p.app, &scope)
        .await
        .unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT path_key IS NOT NULL FROM note_files WHERE id=$1")
            .bind(file.id)
            .fetch_one(&p.app.db)
            .await?
    );
    let list = "What do you remember about me?";
    assert!(
        worker::direct_message(&p.app, &dm(1, actor, "D1", list))
            .await?
            .unwrap()
            .contains("Legacy private Gmail preference")
    );
    assert!(
        !worker::direct_message(&p.app, &dm(2, "U1", "D1", list))
            .await?
            .unwrap()
            .contains("Gmail")
    );
    assert!(
        !worker::direct_message(&p.app, &dm(3, actor, "D2", list))
            .await?
            .unwrap()
            .contains("Gmail")
    );
    let mut req = Request::get("/api/memory").body(Body::empty())?;
    *req.headers_mut() = p.headers.clone();
    let res = web::router(p.app.clone()).oneshot(req).await?;
    let page: Value = serde_json::from_slice(&to_bytes(res.into_body(), 65536).await?)?;
    assert_eq!(page["total"], 0);
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Nothing."));
    p.ask(4, "U1", "What does the channel know?").await?;
    assert!(
        !p.providers
            .prompts
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains("Legacy private")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn unavailable_database_never_confirms_a_saved_note(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("I'll always remember that."));
    sqlx::query("ALTER TABLE note_files RENAME TO note_files_unavailable")
        .execute(&p.app.db)
        .await?;
    p.ask(1, "U2", "Remember that I use Gmail for email")
        .await?;
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].3.contains("couldn’t save"), "{}", posts[0].3);
    assert!(!posts[0].3.contains("Note saved"));
    assert!(!posts[0].3.to_lowercase().contains("always remember"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn personal_notes_stay_in_the_senders_dm(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let dm = |n, actor: &str, text: &str| {
        let mut e = question(n, actor, text);
        e.channel = "D1".into();
        e
    };
    let before = p.providers.prompts.lock().unwrap().len();
    let saved = worker::direct_message(&p.app, &dm(31, "U2", "Remember kyoto is my dog"))
        .await?
        .unwrap();
    assert!(saved.contains("Personal note saved in MEMORY.md: kyoto is my dog"));
    assert!(
        worker::direct_message(&p.app, &dm(32, "U2", "Forget that kyoto is my dog"))
            .await?
            .unwrap()
            .contains("Removed")
    );
    assert_eq!(p.providers.prompts.lock().unwrap().len(), before);
    let first = dm(1, "U2", "Remember that I use Gmail for email");
    let list = "What do you remember about me?";
    assert!(
        worker::direct_message(&p.app, &first)
            .await?
            .unwrap()
            .contains("Personal note saved")
    );
    assert!(worker::direct_message(&p.app, &first).await?.is_none());
    assert!(
        !worker::direct_message(&p.app, &dm(2, "U1", list))
            .await?
            .unwrap()
            .contains("Gmail")
    );
    assert!(
        worker::direct_message(&p.app, &dm(3, "U2", list))
            .await?
            .unwrap()
            .contains("Gmail")
    );
    let mut rotated = dm(33, "U2", "What do you remember about Gmail?");
    rotated.channel = "D2".into();
    let recalled = worker::direct_message(&p.app, &rotated).await?.unwrap();
    assert!(recalled.contains("MEMORY.md") && recalled.contains("Gmail"));
    rotated.actor = "U1".into();
    let denied = worker::direct_message(&p.app, &rotated).await?.unwrap();
    assert!(!denied.contains("I use Gmail for email"));
    let grants = "SELECT coalesce(jsonb_agg(to_jsonb(g) ORDER BY g.channel,g.plugin_id,g.connection_id,g.operation),'[]'::jsonb)::text FROM channel_grants g";
    let before: String = sqlx::query_scalar(grants).fetch_one(&p.app.db).await?;
    p.slack.offline.store(true, Ordering::Relaxed);
    let withheld = worker::direct_message(&p.app, &dm(7, "U2", list))
        .await?
        .unwrap();
    assert!(withheld.contains("couldn’t complete") && !withheld.contains("Gmail"));
    let after: String = sqlx::query_scalar(grants).fetch_one(&p.app.db).await?;
    assert_eq!(after, before);
    p.slack.offline.store(false, Ordering::Relaxed);
    assert!(
        worker::direct_message(&p.app, &dm(8, "U2", list))
            .await?
            .unwrap()
            .contains("Gmail")
    );
    assert!(
        worker::direct_message(
            &p.app,
            &dm(4, "U2", "Remember that I use Outlook for email")
        )
        .await?
        .unwrap()
        .contains("saved")
    );
    let result = worker::direct_message(&p.app, &dm(5, "U2", list))
        .await?
        .unwrap();
    assert!(result.contains("Outlook") && !result.contains("Gmail"));
    let mut req = Request::get("/api/memory").body(Body::empty())?;
    *req.headers_mut() = p.headers.clone();
    let res = web::router(p.app.clone()).oneshot(req).await?;
    let page: Value = serde_json::from_slice(&to_bytes(res.into_body(), 65536).await?)?;
    assert_eq!(page["total"], 0);
    assert!(
        worker::direct_message(&p.app, &dm(6, "U2", "Forget that I use Outlook for email"))
            .await?
            .unwrap()
            .contains("Removed")
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn thread_wake_uses_latest_turn_once(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "schedule_thread",
        json!({"delay_seconds":900,"prompt":"Check the build again"}),
    )]));
    let id = p
        .ask(1, "U2", "Check the build again in 15 minutes")
        .await?;
    let count =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM thread_wakes").fetch_one(&p.app.db);
    assert_eq!(count().await?, 0);
    assert!(
        p.slack.sent.lock().unwrap()[0]
            .3
            .contains("Check the build again")
    );
    p.ask(2, "U2", &format!("confirm {id}")).await?;
    assert_eq!(count().await?, 1);
    queue::wakes::enqueue_due(&p.app).await?;
    assert!(queue::claim(&p.app).await?.is_none());
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("The build is still running."));
    p.ask(3, "U1", "Check build number 874").await?;
    sqlx::query("UPDATE thread_wakes SET due_at=now()-interval '1 second'")
        .execute(&p.app.db)
        .await?;
    tokio::try_join!(
        queue::wakes::enqueue_due(&p.app),
        queue::wakes::enqueue_due(&p.app)
    )?;
    assert_eq!(count().await?, 0);
    let job = p.take(Stage::Read).await?;
    assert!(job.scheduled && job.text.contains("Check the build again"));
    assert_eq!(job.actor, "U2");
    assert_eq!(job.root, "100.000001");
    assert!(queue::claim(&p.app).await?.is_none());
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Build completed."));
    worker::process(&p.app, &job).await?;
    p.step(Stage::Send).await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let prompt = prompts.last().unwrap();
    assert!(prompt["messages"].to_string().contains("874"));
    let tools = prompt["tools"].as_array().unwrap();
    for name in [
        "schedule_thread",
        "memory_save",
        "memory_write",
        "memory_edit",
        "memory_move",
        "memory_delete",
        "linear_create_issue",
        "slack_set_response_mode",
    ] {
        assert!(
            !tools.iter().any(|t| t["function"]["name"] == name),
            "{name}"
        );
    }
    assert!(
        p.slack
            .sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .3
            .contains("Build completed.")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn thread_wake_respects_mute_and_requester(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "schedule_thread",
        json!({"delay_seconds":60,"prompt":"Remind us to take a break"}),
    )]));
    let id = p
        .ask(1, "U2", "Remind us to take a break in a minute")
        .await?;
    let mut wrong = question(2, "U1", &format!("confirm {id}"));
    wrong.mention = true;
    assert!(queue::admit(&p.app, &wrong).await?);
    p.step(Stage::Read).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM thread_wakes")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    p.ask(3, "U2", &format!("confirm {id}")).await?;
    assert_eq!(
        sqlx::query("UPDATE thread_wakes SET due_at=now()")
            .execute(&p.app.db)
            .await?
            .rows_affected(),
        1
    );
    sqlx::query("UPDATE queue_threads SET muted=true")
        .execute(&p.app.db)
        .await?;
    queue::wakes::enqueue_due(&p.app).await?;
    assert!(queue::claim(&p.app).await?.is_none());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM thread_wakes")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

async fn stored_bookmarks(p: &Pilot, personal: bool) -> Result<Vec<notes::Version>> {
    let scope = if personal {
        notes::personal::canonical_scope("U2")
    } else {
        notes::Scope::Channel {
            channel: "C1".into(),
            revision: workspace(&p.app).await?.scope_revision,
        }
    };
    let key = scope.key(&p.app.config).unwrap();
    let mut db = p.app.db.acquire().await?;
    Ok(notes::load(&p.app, &mut db, &key)
        .await
        .unwrap()
        .into_iter()
        .map(|file| file.current)
        .collect())
}

const TRACKER: &str = "https://linear.app/example/issue/PAS-123";

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn unshared_slack_link_stays_plain(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.configure(json!({"provider":"linear","key":"fixture-secret-linear:writer"}))
        .await?;
    p.ask(
        1,
        "U2",
        &format!("Remember Release tracker <{TRACKER}|Wrong issue>"),
    )
    .await?;
    assert!(p.slack.sent.lock().unwrap()[0].3.contains("Note saved"));
    let files = stored_bookmarks(&p, false).await?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].markdown, format!("Release tracker {TRACKER}"));
    assert!(files[0].link.is_none());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn saved_links_round_trip_in_channel_and_dm(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let url = TRACKER;
    let text = format!("Release tracker <{url}|https://example.org/wrong> remember this");
    let bare = notes::links::resolve(&p.app.tools.registry, None, url).unwrap();
    p.providers.external.lock().unwrap().clear();
    p.providers.calls.lock().unwrap().clear();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Found it."));
    p.ask(1, "U2", &text).await?;
    assert!(p.slack.sent.lock().unwrap()[0].3.contains("Note saved"));
    let files = stored_bookmarks(&p, false).await?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].markdown, "Release tracker");
    assert_eq!(files[0].link.as_ref(), Some(&bare));
    let mut e = question(2, "U1", "Find the release tracker");
    e.root = e.ts.clone();
    e.mention = true;
    assert!(queue::admit(&p.app, &e).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    let wire = p.providers.prompts.lock().unwrap().last().unwrap()["messages"].to_string();
    assert!(wire.contains("Saved link: Linear issue") && wire.contains(url));
    p.ask(3, "U2", "forget that link").await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    let dm = |n, actor, text: &str| Event {
        channel: "D1".into(),
        ..question(n, actor, text)
    };
    assert!(
        worker::direct_message(&p.app, &dm(4, "U2", &text))
            .await?
            .unwrap()
            .contains("saved")
    );
    let files = stored_bookmarks(&p, true).await?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].markdown, "Release tracker");
    assert_eq!(files[0].link.as_ref(), Some(&bare));
    assert!(
        !worker::direct_message(&p.app, &dm(5, "U1", "list my notes"))
            .await?
            .unwrap()
            .contains(url)
    );
    assert!(
        worker::direct_message(&p.app, &dm(6, "U2", "list my notes"))
            .await?
            .unwrap()
            .contains(url)
    );
    assert!(
        worker::direct_message(&p.app, &dm(7, "U2", "forget that link"))
            .await?
            .unwrap()
            .contains("Removed")
    );
    for (n, body) in [
        (8, format!("Malformed <{url}|one|two>")),
        (9, format!("Multiple {url} https://example.org/other")),
    ] {
        p.ask(n, "U2", &format!("Remember {body}")).await?;
        let files = stored_bookmarks(&p, false).await?;
        assert!(files.iter().any(|v| v.markdown == body && v.link.is_none()));
    }
    assert!(p.providers.external.lock().unwrap().is_empty());
    assert!(p.providers.calls.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn attributed_topics_are_shared_but_edits_are_speaker_scoped(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers.prompts.lock().unwrap().clear();
    *p.slack.display_name.lock().unwrap() = Some("Pascal".into());
    let scope = crate::notes::Scope::Channel {
        channel: "C1".into(),
        revision: workspace(&p.app).await?.scope_revision,
    };
    let reader = crate::notes::Audience {
        scope: &scope,
        actor: "U3",
        pinned: None,
    };
    for (n, actor, fact, rewrite) in [
        (
            1,
            "U2",
            "kyoto is my dog",
            "{speaker}’s dog is named Kyoto.",
        ),
        (2, "U2", "Milo is my cat", "{speaker}’s cat is named Milo."),
        (3, "U2", "Nova is my dog", "{speaker}’s dog is named Nova."),
        (4, "U3", "Nero is my dog", "{speaker}’s dog is named Nero."),
    ] {
        p.providers.choices.lock().unwrap().push_back(batch(&[(
            "submit",
            json!({"topic":"pets","fact":rewrite,"replace":usize::from(n==3)}),
        )]));
        let prefix = if n == 3 { "actually," } else { "also" };
        p.ask(n, actor, &format!("Remember {prefix} {fact}"))
            .await?;
        let file = reader
            .read(&p.app, "channel/pets.md")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(file.current.revision, n.min(3) as i64);
        let body = &file.current.markdown;
        if n == 1 {
            assert_eq!(body, "Pascal (U2)’s dog is named Kyoto.");
            assert_eq!(p.providers.prompts.lock().unwrap().len(), 1);
        }
        if n >= 3 {
            assert_eq!(file.current.origins.len(), 2);
            assert_eq!(file.current.origins[0].author, "Pascal (U2)");
            assert_eq!(file.current.origins[0].message_ts, "300.000003");
            assert_eq!(file.current.origins[1].message_ts, "300.000002");
            assert!(body.contains("Nova") && body.contains("Milo") && !body.contains("Kyoto"));
            assert!(
                !p.slack
                    .sent
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .3
                    .contains("Milo")
            );
        }
    }
    let mut event = question(5, "U1", "Whose dog is Nova?");
    event.root = event.ts.clone();
    event.mention = true;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Pascal (U2)."));
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    assert!(
        p.providers.prompts.lock().unwrap().last().unwrap()["messages"]
            .to_string()
            .contains("Pascal (U2)’s dog is named Nova.")
    );
    let wire = p.providers.prompts.lock().unwrap().last().unwrap()["messages"].to_string();
    assert!(wire.contains("origins") && wire.contains("300.000003"));
    let provenance = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM note_operations WHERE octet_length(request)>32",
        )
        .fetch_one(&p.app.db)
    };
    p.ask(6, "U3", "Forget the note channel/pets.md").await?;
    assert_eq!(provenance().await?, 4);
    p.ask(7, "U2", "Forget the note channel/pets.md").await?;
    assert_eq!(provenance().await?, 1);
    let remaining = reader.search(&p.app, "").await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert!(
        remaining[0]
            .current
            .markdown
            .contains("Pascal (U3)’s dog is named Nero.")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn note_rewrite_uses_rig_wording_and_new_topic(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.prompts.lock().unwrap().clear();
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "submit",
        json!({
            "topic":"release-rotation","fact":"{speaker} coordinates Thursday releases.","replace":0
        }),
    )]));
    p.ask(
        1,
        "U2",
        "Remember that on Thursday the releases are coordinated by me",
    )
    .await?;
    assert_eq!(p.providers.prompts.lock().unwrap().len(), 1);
    assert_eq!(
        p.slack.sent.lock().unwrap().last().unwrap().3,
        "Note saved: U2 coordinates Thursday releases. (channel/release-rotation.md)."
    );
    p.ask(
        2,
        "U2",
        "Forget that on Thursday the releases are coordinated by me",
    )
    .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn mixed_batch_approval_keeps_read_and_resumes_once(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[
        ("linear_list_teams", json!({})),
        (
            "linear_create_issue",
            json!({"team":"ENG","title":"Mixed batch"}),
        ),
        ("linear_list_projects", json!({})),
    ]));
    let id = p
        .ask(
            1,
            "U2",
            "List Linear teams, create a test issue and list projects",
        )
        .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Created ENG-42 for Engineering."));
    p.ask(2, "U2", &format!("confirm {id}")).await?;
    assert_eq!(writes(&p), 1);
    let last = p.providers.prompts.lock().unwrap().last().unwrap().clone();
    for (id, value) in [
        ("id_linear_list_teams", "Engineering"),
        ("id_linear_create_issue", "ENG-42"),
        ("id_linear_list_projects", "Deferred"),
    ] {
        assert!(
            last["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "tool"
                    && m["tool_call_id"] == id
                    && m.to_string().contains(value)),
            "missing {id}"
        );
    }
    assert!(
        p.slack.updates.lock().unwrap().last().unwrap()["blocks"]
            .to_string()
            .contains("Created ENG-42")
    );
    Ok(())
}
