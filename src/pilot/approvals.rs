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
async fn personal_defaults_require_save_and_follow_only_the_owner(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let tool =
        |value: &str| batch(&[("preference_propose", json!({"topic":"email","value":value}))]);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([tool("Gmail"), smart_reply("Preview")]);
    let id = p
        .ask(
            1,
            "U2",
            "When I want to list email this should always be Gmail",
        )
        .await?;
    let prefs = crate::settings::preferences::load;
    assert!(prefs(&p.app, "U2").await?.is_empty());
    let card: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(id)
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(card["label"], "Save");
    assert!(!card.to_string().contains("Gmail"));
    p.ask(2, "U1", &format!("confirm {id}")).await?;
    assert!(prefs(&p.app, "U2").await?.is_empty());
    p.ask(3, "U2", &format!("confirm {id}")).await?;
    assert_eq!(prefs(&p.app, "U2").await?, ["email → Gmail"]);
    assert!(prefs(&p.app, "U1").await?.is_empty());
    let (nonce, ciphertext): (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT nonce,ciphertext FROM requester_preferences")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(nonce.len(), 24);
    assert!(!String::from_utf8_lossy(&ciphertext).contains("Gmail"));
    for (n, user) in [(4, "U2"), (5, "U1")] {
        let mut e = question(n, user, "List my emails");
        e.mention = true;
        e.root = e.ts.clone();
        p.providers
            .choices
            .lock()
            .unwrap()
            .push_back(smart_reply("Checking mail."));
        assert!(queue::admit(&p.app, &e).await?);
        p.step(Stage::Read).await?;
        p.step(Stage::Send).await?;
        let prompts = p.providers.prompts.lock().unwrap();
        let messages = prompts.last().unwrap()["messages"].as_array().unwrap();
        let current = messages.iter().rfind(|m| m["role"] == "user").unwrap()["content"]
            .as_str()
            .unwrap();
        assert_eq!(current.contains("Gmail"), user == "U2");
        assert!(
            messages[0]
                .to_string()
                .contains("Never promise future memory")
        );
    }
    let dashboard = p.post("/api/preferences", json!({})).await?;
    assert_eq!(dashboard["workspace_count"], 1);
    assert_eq!(dashboard["preferences"], json!([]));
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([tool("forget"), smart_reply("Preview")]);
    let forget = p.ask(6, "U2", "Forget my email preference").await?;
    p.ask(7, "U2", &format!("confirm {forget}")).await?;
    assert!(prefs(&p.app, "U2").await?.is_empty());
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_log WHERE action LIKE 'preference.%' ORDER BY id",
    )
    .fetch_all(&p.app.db)
    .await?;
    assert_eq!(events, ["preference.saved", "preference.removed"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn unbacked_promise_becomes_a_private_offer(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("I'll always default to Gmail."));
    let id = p
        .ask(
            1,
            "U2",
            "When I want to list email this should always be Gmail",
        )
        .await?;
    let (card, answer): (Value, String) =
        sqlx::query_as("SELECT proposal,answer FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(card["label"], "Save");
    assert!(!answer.contains("Gmail"));
    assert!(p.slack.sent.lock().unwrap()[0].3.contains("Until you save"));
    assert!(
        crate::settings::preferences::load(&p.app, "U2")
            .await?
            .is_empty()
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
