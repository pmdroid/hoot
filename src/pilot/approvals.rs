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

/// The same request as the first message of its own thread: no earlier
/// turns, Slack thread or memory are attached.
async fn fresh_proposal(p: &Pilot, n: u32) -> Result<Uuid> {
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_create_issue",
        json!({"team":"ENG","title":"Confidential title"}),
    )]));
    let mut event = question(n, "U2", "Create a test issue");
    event.ts = format!("400.{n:06}");
    event.root = event.ts.clone();
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let read = p.take(Stage::Read).await?;
    worker::process(&p.app, &read).await?;
    if crate::actions::decision(&read).is_none() {
        p.step(Stage::Send).await?;
    }
    Ok(read.id)
}

async fn drafted(p: &Pilot, id: Uuid) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?,
    )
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
async fn durable_dm_decision_and_expiry_use_the_exact_requester_and_receipt(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.slack.durable_approvals.store(true, Ordering::Relaxed);
    let id = proposal(&p, 1).await?;
    let (card, ts): (Value, String) =
        sqlx::query_as("SELECT proposal,reply_ts FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(card["approval_dm"], "DU2");
    assert_eq!(
        p.slack.approval_dms.lock().unwrap().as_slice(),
        &[("U2".to_owned(), "DU2".to_owned())]
    );
    let click = |actor: &str, channel: &str, ephemeral: bool, receipt: &str| {
        json!({"type":"interactive","envelope_id":"card","payload":{
            "type":"block_actions","team":{"id":"T1"},"api_app_id":"A1","user":{"id":actor},
            "container":{"type":"message","channel_id":channel,"is_ephemeral":ephemeral,"message_ts":receipt},
            "actions":[{"type":"button","action_id":"hoot_confirm","block_id":format!("proposal:{id}"),"value":id}]
        }})
    };
    for spoof in [
        click("U3", "DU2", false, &ts),
        click("U2", "DU3", false, &ts),
        click("U2", "C1", true, &ts),
        click("U2", "DU2", false, "100.000004"),
    ] {
        slack::commit(&p.app, &spoof).await?;
        assert!(queue::claim(&p.app).await?.is_none());
    }
    let accepted = click("U2", "DU2", false, &ts);
    slack::commit(&p.app, &accepted).await?;
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    slack::commit(&p.app, &accepted).await?;
    assert!(queue::claim(&p.app).await?.is_none());
    assert_eq!(writes(&p), 1);
    assert!(
        p.slack
            .updates
            .lock()
            .unwrap()
            .iter()
            .all(|edit| edit["channel"] == "DU2")
    );
    let second = proposal(&p, 3).await?;
    due(&p, second).await?;
    edits::sweep(&p.app).await?;
    p.step(Stage::Send).await?;
    let edits = p.slack.updates.lock().unwrap();
    let last = edits.last().unwrap();
    assert_eq!(last["channel"], "DU2");
    assert_eq!(
        last["text"],
        "Approval expired. Ask again to request a new approval."
    );
    assert!(!last.to_string().contains("Confidential title"));
    assert!(!last.to_string().contains("button"));
    Ok(())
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
    assert_eq!(
        edits[0]["text"],
        "Approval expired. Ask again to request a new approval."
    );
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
        "Approval expired. Ask again to request a new approval."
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
async fn channel_write_defaults_require_confirmation_and_admin_can_opt_in(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    p.connected().await?;
    let read = json!({"channel":"C1"});
    let review = p.post("/api/channel/actions", read.clone()).await?;
    assert_eq!(review["allow_all"], false);
    assert_eq!(review["tools"], json!([]));

    // No saved policy: the write waits for a private confirmation.
    let id = proposal(&p, 1).await?;
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?
    );
    assert_eq!(writes(&p), 0);

    // An admin can opt the channel into writes without a preview.
    let saved = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":review["version"],"allow_all":true,"tools":[]}),
        )
        .await?;
    assert_eq!(saved["allow_all"], true);
    assert_eq!(saved["after_outside"], json!([]));
    let id = fresh_proposal(&p, 2).await?;
    assert_eq!(writes(&p), 1);
    let (draft, receipts): (bool, i64) = sqlx::query_as(
        "SELECT proposal IS NOT NULL,(SELECT count(*) FROM channel_action_runs WHERE run_id=$1)
         FROM queue_runs WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!((draft, receipts), (false, 1));
    assert!(!queue::admit(&p.app, &question(2, "U2", "Create a test issue")).await?);
    assert_eq!(writes(&p), 1);

    // A reply in the first thread carries its earlier turns, which the
    // requester did not type in this message: the channel asks again.
    let id = proposal(&p, 3).await?;
    assert!(drafted(&p, id).await?);
    assert_eq!(writes(&p), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_write_after_a_read_asks_until_an_admin_excepts_the_tool(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    p.connected().await?;
    let key = "linear/linear_create_issue";
    let review = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    let open = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":review["version"],"allow_all":true,"tools":[]}),
        )
        .await?;
    let read_then_write = |n: u32| {
        let mut event = question(n, "U2", "List teams and create a test issue");
        event.ts = format!("400.{n:06}");
        event.root = event.ts.clone();
        event.mention = true;
        p.providers.choices.lock().unwrap().push_back(batch(&[
            ("linear_list_teams", json!({})),
            (
                "linear_create_issue",
                json!({"team":"ENG","title":"After a read"}),
            ),
        ]));
        event
    };

    // The read result entered the run before the write was reserved.
    assert!(queue::admit(&p.app, &read_then_write(1)).await?);
    let read = p.take(Stage::Read).await?;
    worker::process(&p.app, &read).await?;
    assert!(drafted(&p, read.id).await?);
    assert_eq!(writes(&p), 0);
    let card: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(read.id)
        .fetch_one(&p.app.db)
        .await?;
    assert!(
        card["always"].is_null(),
        "nothing to add when all are allowed"
    );

    // The exception is per tool, must be a write this channel has, and is
    // kept by a save from a dashboard that does not know the field.
    let wrong =
        json!({"channel":"C1","version":open["version"],"after_outside":["linear/unknown"]});
    let mut req = Request::post("/api/channel/actions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(wrong.to_string()))?;
    req.headers_mut().extend(p.headers.clone());
    assert_eq!(
        web::router(p.app.clone()).oneshot(req).await?.status(),
        StatusCode::CONFLICT
    );
    let excepted = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":open["version"],"after_outside":[key]}),
        )
        .await?;
    assert_eq!(excepted["allow_all"], true);
    assert_eq!(excepted["after_outside"], json!([key]));
    let kept = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":excepted["version"],"allow_all":true,"tools":[]}),
        )
        .await?;
    assert_eq!(kept["after_outside"], json!([key]));
    while let Some(job) = queue::claim(&p.app).await? {
        worker::process(&p.app, &job).await?;
    }
    assert!(queue::admit(&p.app, &read_then_write(2)).await?);
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Created."));
    let read = p.take(Stage::Read).await?;
    worker::process(&p.app, &read).await?;
    assert!(!drafted(&p, read.id).await?);
    assert_eq!(writes(&p), 1);

    // Narrowing the first exception drops what the second can no longer cover.
    let narrowed = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":kept["version"],"allow_all":false,"tools":[]}),
        )
        .await?;
    assert_eq!(narrowed["after_outside"], json!([]));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn recalled_channel_memory_makes_the_first_write_of_a_thread_ask(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    p.connected().await?;
    let review = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    p.post(
        "/api/channel/actions",
        json!({"channel":"C1","version":review["version"],"allow_all":true,"tools":[]}),
    )
    .await?;
    super::recall::seed(&p, "File every issue in ENG.").await?;
    let id = fresh_proposal(&p, 1).await?;
    assert!(drafted(&p, id).await?);
    assert_eq!(writes(&p), 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn outside_content_and_delegated_work_never_get_a_channel_receipt(db: PgPool) -> Result<()> {
    use crate::settings::approvals::reserve;
    let p = Pilot::fresh(db).await?;
    p.connected().await?;
    let key = "linear/linear_create_issue";
    let action = |args: Value, capabilities: &[&str]| crate::tools::Invocation {
        version: crate::tools::INVOCATION_VERSION,
        plugin: "linear".into(),
        revision: "fixture".into(),
        tool: "linear_create_issue".into(),
        operation: "Create".into(),
        connection: Some("shared".into()),
        args,
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        writes: true,
    };
    let plain = action(json!({"team":"ENG","title":"Synthetic"}), &[]);
    let handoff = action(
        json!({"team":"ENG","title":"Synthetic","delegate_to_paws":true}),
        &[],
    );
    let paid = action(json!({"team":"ENG","title":"Paid"}), &["delegate"]);
    let run = |n: u32| {
        let mut event = question(n, "U3", "Create a test issue");
        event.ts = format!("400.{n:06}");
        event.root = event.ts.clone();
        event.mention = true;
        event
    };
    let review = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    let open = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":review["version"],"allow_all":true,"tools":[]}),
        )
        .await?;

    // Everything is allowed, yet a run holding outside content gets no
    // receipt and delegated or paid work never does. The plain call in a
    // clean run still reserves once.
    assert!(queue::admit(&p.app, &run(1)).await?);
    let first = p.take(Stage::Read).await?;
    let none = Value::Null;
    assert!(
        reserve(&p.app, &first, &plain, &none, true)
            .await?
            .is_none()
    );
    for call in [&handoff, &paid] {
        assert!(reserve(&p.app, &first, call, &none, false).await?.is_none());
        assert!(reserve(&p.app, &first, call, &none, true).await?.is_none());
        assert!(
            crate::settings::approvals::button(&p.app, &first, call, &none)
                .await
                .is_none()
        );
    }
    assert!(
        reserve(&p.app, &first, &plain, &none, false)
            .await?
            .is_some()
    );

    // With the tool excepted, a run holding outside content reserves again.
    // The exception shares its key with the hand-off call and still does not
    // cover it, and no stored list can cover a paid tool.
    p.post(
        "/api/channel/actions",
        json!({"channel":"C1","version":open["version"],"allow_all":true,"tools":[],"after_outside":[key]}),
    )
    .await?;
    assert!(queue::admit(&p.app, &run(2)).await?);
    let second = p.take(Stage::Read).await?;
    for call in [&handoff, &paid] {
        assert!(reserve(&p.app, &second, call, &none, true).await?.is_none());
        assert!(
            reserve(&p.app, &second, call, &none, false)
                .await?
                .is_none()
        );
    }
    assert!(
        reserve(&p.app, &second, &plain, &none, true)
            .await?
            .is_some()
    );

    // An admin's "always allow" on the card refuses the same calls.
    let admin = {
        let mut job = second.clone();
        job.actor = "U1".into();
        job
    };
    let review = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    let listed = p
        .post(
            "/api/channel/actions",
            json!({"channel":"C1","version":review["version"],"allow_all":false,"tools":[]}),
        )
        .await?;
    let button = json!({"version":listed["version"],"tool":key});
    for call in [&handoff, &paid] {
        assert!(
            crate::settings::approvals::remember(&p.app, &admin, call, &button, &none)
                .await
                .is_err()
        );
    }
    let saved = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    assert_eq!(saved["tools"], json!([]));
    crate::settings::approvals::remember(&p.app, &admin, &plain, &button, &none)
        .await
        .map_err(|_| anyhow::anyhow!("an ordinary write can be remembered"))?;
    let saved = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    assert_eq!(saved["tools"], json!([key]));
    assert_eq!(writes(&p), 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_write_defaults_require_grants_on_both_run_and_channel(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    p.connected().await?;
    let switch = |on| {
        sqlx::query(
            "UPDATE channel_grants SET approved=$1 WHERE channel='C1' AND operation='write'",
        )
        .bind(on)
        .execute(&p.app.db)
    };
    let action = crate::tools::Invocation {
        version: crate::tools::INVOCATION_VERSION,
        plugin: "linear".into(),
        revision: "fixture".into(),
        tool: "linear_create_issue".into(),
        operation: "Create".into(),
        connection: Some("shared".into()),
        args: json!({"team":"ENG","title":"Synthetic"}),
        capabilities: vec![],
        writes: true,
    };

    // A grant added after admission does not authorize an already queued run.
    switch(false).await?;
    let first = question(1, "U2", "Create a test issue");
    assert!(queue::admit(&p.app, &first).await?);
    let old = p.take(Stage::Read).await?;
    let review = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    assert_eq!(review["allow_all"], false);
    assert_eq!(review["available"], json!([]));
    assert!(
        crate::settings::approvals::reserve(&p.app, &old, &action, &Value::Null, false)
            .await?
            .is_none()
    );
    switch(true).await?;
    assert!(
        crate::settings::approvals::reserve(&p.app, &old, &action, &Value::Null, false)
            .await?
            .is_none()
    );

    // With writes allowed for the channel, a fresh run with the grant can
    // reserve once; revocation still blocks it.
    let review = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    p.post(
        "/api/channel/actions",
        json!({"channel":"C1","version":review["version"],"allow_all":true,"tools":[]}),
    )
    .await?;
    let mut second = question(2, "U3", "Create a test issue");
    second.root = "100.000002".into();
    second.mention = true;
    assert!(queue::admit(&p.app, &second).await?);
    let granted = p.take(Stage::Read).await?;
    switch(false).await?;
    assert!(
        crate::settings::approvals::reserve(&p.app, &granted, &action, &Value::Null, false)
            .await?
            .is_none()
    );
    switch(true).await?;
    assert!(
        crate::settings::approvals::reserve(&p.app, &granted, &action, &Value::Null, false)
            .await?
            .is_some()
    );
    assert!(
        crate::settings::approvals::reserve(&p.app, &granted, &action, &Value::Null, false)
            .await
            .is_err()
    );
    assert_eq!(writes(&p), 0);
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
    fresh_proposal(&p, 3).await?;
    assert_eq!(writes(&p), 2);

    // In the first thread the earlier turns are outside content, so the same
    // tool asks. The card offers no second "always allow" that would not help.
    let id = proposal(&p, 4).await?;
    assert_eq!(writes(&p), 2);
    let card: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(id)
        .fetch_one(&p.app.db)
        .await?;
    assert!(card["always"].is_null());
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
async fn approval_resume_stops_when_memory_document_changes(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Noted for this reply."));
    p.ask(1, "U1", "Where does Goembed live?").await?;
    let pin = super::recall::seed(&p, "Goembed lives in sample-api.").await?;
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
                .any(|m| {
                    m["document"] == "MEMORY.md" && m["markdown"] == "Goembed lives in sample-api."
                })
        }),
        "the paused turn must have received the exact stored document"
    );
    let proposal: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(id)
        .fetch_one(&p.app.db)
        .await?;
    use base64::{Engine, engine::general_purpose::STANDARD};
    let ciphertext = STANDARD.decode(proposal["rig_run"].as_str().unwrap())?;
    let plaintext = crate::visuals::open(
        &p.app.config,
        &p.app.config.key_id,
        id,
        "rig_run",
        &ciphertext,
    )?;
    let checkpoint: Value = serde_json::from_slice(&plaintext)?;
    assert_eq!(checkpoint["pins"], json!([pin]));
    super::recall::seed(&p, "Goembed moved to a different repository.").await?;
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
        "memory_write",
        "memory_edit",
        "memory_append",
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

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn linear_preview_keeps_project_choice_while_waiting_for_team(db: PgPool) -> Result<()> {
    const PROJECT: &str = "47ebcb71-012d-415c-8c28-46158ce51c39";
    let p = Pilot::new(db.clone()).await?;
    p.connected().await?;
    p.slack.supports_choices.store(true, Ordering::Relaxed);
    p.slack.durable_approvals.store(true, Ordering::Relaxed);
    let prepare = |args: Value, result: Value| {
        p.providers
            .choices
            .lock()
            .unwrap()
            .push_back(batch(&[("linear_create_issue", args)]));
        *p.providers.next_result.lock().unwrap() = Some(result);
    };
    let selection = |block: Value| {
        json!({"type":"interactive","envelope_id":"picker",
        "payload":{"type":"block_actions","team":{"id":"T1"},"api_app_id":"A1","user":{"id":"U2"},
        "container":{"type":"message","is_ephemeral":false,"channel_id":"DU2","message_ts":"123.000999"},
        "actions":[{"type":"static_select","action_id":"hoot_choose","block_id":block,"selected_option":{"value":"0"}}]}})
    };
    prepare(
        json!({"project":"Launch","title":"Refine the release"}),
        json!({"clarification":"Which Launch project?","choices":[
            {"label":"Launch Platform","value":PROJECT},
            {"label":"Launch Desktop","value":"b13262a5-3e40-4721-bad3-28f21bc3898e"}
        ]}),
    );
    assert!(queue::admit(&p.app, &question(1, "U2", "Create an issue for Launch")).await?);
    let first = p.take(Stage::Read).await?;
    worker::process(&p.app, &first).await?;
    let first_block = p.slack.choice_cards.lock().unwrap()[0].3[1]["block_id"].clone();
    assert_eq!(writes(&p), 0);
    crate::slack::commit(&p.app, &selection(first_block.clone())).await?;

    prepare(
        json!({"project":PROJECT,"title":"Refine the release"}),
        json!({"clarification":"Which team owns this project issue?","choices":[
            {"label":"Engineering","value":"ENG"}, {"label":"Operations","value":"OPS"}
        ]}),
    );
    let second = p.take(Stage::Read).await?;
    assert_eq!(second.id, first.id);
    worker::process(&p.app, &second).await?;
    let second_block = p.slack.choice_cards.lock().unwrap()[1].3[1]["block_id"].clone();
    assert_ne!(second_block, first_block);
    crate::slack::commit(&p.app, &selection(first_block)).await?;
    let waiting: bool = sqlx::query_scalar(
        "SELECT stage='read' AND token IS NULL AND ready_at>now() AND mcp_selected IS NULL
                AND mcp_choice IS NULL AND mcp_delivery_channel='DU2'
         FROM queue_runs WHERE id=$1",
    )
    .bind(first.id)
    .fetch_one(&db)
    .await?;
    assert!(
        waiting,
        "stale first-card click must leave the same run parked for its second choice"
    );
    crate::slack::commit(&p.app, &selection(second_block)).await?;

    let verified_target = json!({"project":PROJECT,"project_name":"Launch Platform",
        "team":"ENG","team_id":"88be0f32-94bf-4c30-bf6f-31b9e7030a0c"});
    prepare(
        json!({"project":PROJECT,"team":"ENG","title":"Refine the release"}),
        verified_target.clone(),
    );
    let resumed = p.take(Stage::Read).await?;
    assert_eq!(resumed.id, first.id);
    worker::process(&p.app, &resumed).await?;
    assert!(p.providers.prompts.lock().unwrap().iter().any(|prompt| {
        prompt["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["content"].as_str().is_some_and(|text| {
                    text.contains("Verified choice made by the requester")
                        && text.contains(&format!("\"value\":\"{PROJECT}\""))
                        && text.contains("\"value\":\"ENG\"")
                })
            })
    }));
    assert_eq!(writes(&p), 0);
    p.step(Stage::Send).await?;
    let stored_target: Value =
        sqlx::query_scalar("SELECT proposal->'target' FROM queue_runs WHERE id=$1")
            .bind(first.id)
            .fetch_one(&db)
            .await?;
    assert_eq!(stored_target, verified_target);
    // Confirmation first reads the destination again. Return the same
    // project/team from the fixture; its default project is unrelated.
    *p.providers.next_result.lock().unwrap() = Some(verified_target);
    p.confirm_private_proposal(first.id, "U2", "DU2").await?;
    assert_eq!(writes(&p), 1);
    let calls = p.providers.calls.lock().unwrap();
    assert!(calls.ends_with(&[("linear".into(), false), ("linear".into(), true)]));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn staged_linear_handoff_uses_personal_actor_and_records_verified_origin(
    db: PgPool,
) -> Result<()> {
    use anyhow::Context;
    use axum::{Json, Router, http::HeaderMap, response::IntoResponse, routing::post};
    use std::sync::{Arc, Mutex, atomic::AtomicUsize};

    let mut p = Pilot::new(db.clone()).await?;
    p.connected().await?;
    let (binding, workspace, project) =
        crate::paws_webhooks::paired_origin_fixture_for_linear(&p.app).await;
    crate::settings::personal_oauth::handoff::fixture(&mut p.app, binding, workspace, project)
        .await?;
    let issue_state = Arc::new(Mutex::new(None::<Value>));
    let writes = Arc::new(AtomicUsize::new(0));
    let observed = issue_state.clone();
    let requests = writes.clone();
    let human = Uuid::from_u128(105);
    let delegate = Uuid::from_u128(104);
    let org = Uuid::from_u128(101);
    let team = Uuid::from_u128(102);
    let linear_project = Uuid::from_u128(103);

    let server = Router::new().route("/graphql", post(move |headers:HeaderMap,Json(body):Json<Value>| {
        let observed=observed.clone();
        let requests=requests.clone();
        async move{
            assert_eq!(headers["authorization"],"Bearer linear-personal-token-fixture");
            let op=body["query"].as_str().unwrap();
            let data=if op.contains("HootLinearDelegationDestination"){
                assert_eq!(body["variables"]["filter"]["id"]["eq"],json!(linear_project));
                assert_eq!(body["variables"]["filter"]["accessibleTeams"]["some"]["id"]["eq"],json!(team));
                assert_eq!(body["variables"]["delegate"]["id"]["eq"],json!(delegate));
                json!({"viewer":{"id":human,"app":false,"active":true,"guest":false,"organization":{"id":org}},
                    "projects":{"nodes":[{"id":linear_project,"name":"Staging project"}]},
                    "users":{"nodes":[{"id":delegate,"app":true,"active":true}]}})
            } else if op.contains("HootLinearDelegationCreate") {
                let input=&body["variables"]["input"];
                assert_eq!(input["title"],"Synthetic Linear handoff");
                assert_eq!(input["description"],"Test only");
                assert_eq!(input["assigneeId"],json!(human));
                assert_eq!(input["delegateId"],json!(delegate));
                assert_eq!(input["teamId"],json!(team));
                assert_eq!(input["projectId"],json!(linear_project));
                assert_eq!(input.as_object().unwrap().len(),7,"no Slack identity or metadata");
                assert_eq!(requests.fetch_add(1,Ordering::SeqCst),0,"no second mutation");
                let issue=json!({"id":input["id"],"identifier":"ENG-42","url":"https://linear.app/fixture/issue/ENG-42",
                    "title":input["title"],"state":{"name":"Todo"},"creator":{"id":human},"assignee":{"id":human},
                    "delegate":{"id":delegate,"app":true},"team":{"id":team,"key":"ENG"},
                    "project":{"id":linear_project,"name":"Staging project"}});
                *observed.lock().unwrap()=Some(issue);
                // Commit happened, but the transport lost the successful
                // response. Host must read the claimed UUID, never resubmit.
                return StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else if op.contains("HootLinearDelegationLookup") {
                let issue=observed.lock().unwrap().clone().unwrap();
                assert_eq!(body["variables"]["ids"],json!([issue["id"]]));
                json!({"issues":{"nodes":[issue]}})
            } else {panic!("unexpected Linear operation")};
            Json(json!({"data":data})).into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    Arc::get_mut(&mut p.app.setup)
        .context("fixture setup has other owners")?
        .endpoint = Some(url);
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_create_issue",
        json!({
            "team":"ENG","project":linear_project,"title":"Synthetic Linear handoff",
            "description":"Test only","delegate_to_paws":true,
        }),
    )]));
    let original = p
        .ask(1, "U2", "File and delegate the synthetic issue to Paws")
        .await?;
    assert_eq!(writes.load(Ordering::SeqCst), 0, "no premature mutation");

    p.ask(2, "U3", &format!("confirm {original}")).await?;
    assert_eq!(
        writes.load(Ordering::SeqCst),
        0,
        "no mismatched actor mutation"
    );
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Linear delegated ENG-42."));
    p.ask(3, "U2", &format!("confirm {original}")).await?;
    assert_eq!(writes.load(Ordering::SeqCst), 1);

    let persisted: (String,String,Uuid,Uuid,Uuid,i64) = sqlx::query_as(
        "SELECT actor,channel,issue_id,linear_user_id,linear_organization_id,personal_connection_revision
         FROM linear_paws_notification_origins WHERE binding_id=$1"
    ).bind(binding).fetch_one(&db).await?;
    assert_eq!(persisted.0, "U2");
    assert_eq!(persisted.1, "C1");
    assert_eq!(
        persisted.2,
        serde_json::from_value::<Uuid>(
            issue_state.lock().unwrap().as_ref().unwrap()["id"].clone()
        )?
    );
    assert_eq!(persisted.3, human);
    assert_eq!(persisted.4, org);
    assert_eq!(
        persisted.5, 17,
        "personal settings revision differs from channel credentials"
    );
    p.ask(4, "U2", &format!("confirm {original}")).await?;
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "replay cannot mutate again"
    );
    task.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn write_card_is_host_rendered_and_approval_is_bound_to_the_call(db: PgPool) -> Result<()> {
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let last_edit = |p: &Pilot| {
        p.slack.updates.lock().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for (n, path, value) in [
        (1, "{action,Plugin,args,title}", json!("Another title")),
        (3, "{target,team_id}", json!("other")),
        (5, "{confirm,digest}", json!("0".repeat(64))),
        (7, "{confirm}", Value::Null),
    ] {
        let id = proposal(&p, n).await?;
        if n == 1 {
            // The card is the call itself: app, tool, arguments and the
            // resolved target. The plugin's own sentence is not on it.
            let text = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
            assert!(text.starts_with("Proposed action\nLinear · linear_create_issue\nArguments\n• team: ENG\n• title: Confidential title\nResolved target\n"), "{text}");
            assert!(text.contains("\n• team_id: team\n"), "{text}");
            assert!(!text.contains("Create a Linear issue"), "{text}");
            let digest: String = sqlx::query_scalar(
                "SELECT proposal#>>'{confirm,digest}' FROM queue_runs WHERE id=$1",
            )
            .bind(id)
            .fetch_one(&p.app.db)
            .await?;
            assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        sqlx::query("UPDATE queue_runs SET proposal=jsonb_set(proposal,$2::text[],$3) WHERE id=$1")
            .bind(id)
            .bind(path)
            .bind(value)
            .execute(&p.app.db)
            .await?;
        p.ask(n + 1, "U2", &format!("confirm {id}")).await?;
        assert!(
            last_edit(&p).contains("no longer matches the action you approved"),
            "{path}"
        );
        assert_eq!(writes(&p), 0, "{path}");
    }
    let refused = log.named("run.confirm");
    for reason in ["call_changed", "unbound_proposal"] {
        assert!(
            refused
                .iter()
                .any(|e| e.get("outcome").is_some_and(|v| v == "refused")
                    && e.get("reason").is_some_and(|v| v == reason)),
            "{reason}"
        );
    }
    // The unchanged call still runs.
    let id = proposal(&p, 9).await?;
    p.ask(10, "U2", &format!("confirm {id}")).await?;
    assert_eq!(writes(&p), 1);
    assert!(last_edit(&p).starts_with("✅"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn workflow_card_shows_the_planned_mutation_and_only_that_is_sent(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    p.connected().await?;
    const ISSUE: &str = "11111111-2222-4333-8444-555555555555";
    let mutations = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen = mutations.clone();
    let router = axum::Router::new().route(
        "/",
        axum::routing::post(move |body: String| {
            let seen = seen.clone();
            async move {
                if body.contains("mutation") {
                    seen.lock().unwrap().push(serde_json::from_str(&body).unwrap());
                    return axum::Json(json!({"errors":[{"message":"uncertain"}]}));
                }
                axum::Json(json!({"data":{"issue":{"identifier":"ENG-42","id":ISSUE,"title":"Fix","project":null,"url":"https://linear.app/team/issue/ENG-42","state":{"name":"Todo"},"team":{"key":"ENG","states":{"nodes":[{"id":ISSUE,"name":"Done"}]}}}}}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    Arc::get_mut(&mut p.app.setup).unwrap().endpoint =
        Some(format!("http://{}", listener.local_addr()?));
    p.app.http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let propose = |n: u32| {
        let change = batch(&[(
            "linear_update_status",
            json!({"identifier":"ENG-42","status":"Done"}),
        )]);
        p.providers.choices.lock().unwrap().push_back(change);
        p.ask(n, "U1", "Mark ENG-42 done")
    };
    let id = propose(1).await?;
    let text = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(text.contains("· linear_update_status\nArguments\n• identifier: ENG-42\n• status: Done\nResolved target\n"), "{text}");
    assert!(
        text.contains("\nRequest sent on approval · POST "),
        "{text}"
    );
    assert!(text.contains("\n• operation: issueUpdate\n"), "{text}");
    assert!(text.contains("stateId"), "{text}");
    let bound: String =
        sqlx::query_scalar("SELECT proposal#>>'{confirm,request}' FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(bound.len(), 64);
    // A card bound to another mutation is refused before anything is sent.
    sqlx::query(
        "UPDATE queue_runs SET proposal=jsonb_set(proposal,'{confirm,request}',$2) WHERE id=$1",
    )
    .bind(id)
    .bind(json!("0".repeat(64)))
    .execute(&p.app.db)
    .await?;
    p.ask(2, "U1", &format!("confirm {id}")).await?;
    let edit = |p: &Pilot| {
        p.slack.updates.lock().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(edit(&p).contains("no longer matches"), "{}", edit(&p));
    assert!(mutations.lock().unwrap().is_empty());
    let id = propose(3).await?;
    p.ask(4, "U1", &format!("confirm {id}")).await?;
    let sent = mutations.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["variables"]["input"]["stateId"], ISSUE);
    assert!(edit(&p).contains("won’t retry"), "{}", edit(&p));
    Ok(())
}
