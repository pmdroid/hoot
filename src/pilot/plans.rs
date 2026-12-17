use super::*;
use crate::plan::PlanSnapshot;

fn plan(title: &str) -> Value {
    json!({"title": title, "tasks": [
        {"id": "checks", "title": "Find the failing check", "status": "complete"},
        {"id": "logs", "title": "Inspect the failure", "status": "in_progress"},
        {"id": "fix", "title": "Suggest a fix", "status": "pending"}
    ]})
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn fast_and_slow_plan_publication_and_privacy(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("update_plan", plan("Investigate the build"))]),
        smart_reply("Fast answer"),
    ]);
    p.ask(1, "U2", "Quick question").await?;
    assert!(p.slack.plan_posts.lock().unwrap().is_empty());
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);

    p.providers.slow_chat.store(true, Ordering::Relaxed);
    p.providers.choices.lock().unwrap().extend([
        batch(&[("update_plan", plan("Investigate the slow build"))]),
        batch(&[("update_plan", plan("Investigate the slow build"))]),
        smart_reply("Slow answer"),
    ]);
    p.ask(2, "U2", "Slow question").await?;
    {
        let posts = p.slack.plan_posts.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0]["thread_ts"], "100.000001");
        assert_eq!(posts[0]["blocks"][0]["type"], "plan");
        assert!(posts[0].get("reply_broadcast").is_none());
        let tasks = posts[0]["blocks"][0]["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 3);
        let mut ids = std::collections::HashSet::new();
        for task in tasks {
            assert!(ids.insert(task["task_id"].as_str().unwrap().to_owned()));
            assert!(matches!(
                task["status"].as_str().unwrap(),
                "pending" | "in_progress" | "complete" | "error"
            ));
        }
        assert!(!serde_json::to_string(&*posts)?.contains("Bearer"));
    }
    {
        let updates = p.slack.updates.lock().unwrap();
        assert!(
            updates.last().unwrap()["ts"]
                .as_str()
                .is_some_and(|ts| ts != "100.000001")
        );
    }
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM queue_plans WHERE sealed::text LIKE '%Find the failing check%'",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(leaked, 0);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 2);
    Ok(())
}

#[test]
fn plan_snapshot_validation_and_waiting_render_are_plain_public_text() {
    let good: PlanSnapshot = serde_json::from_value(plan("Investigate")).unwrap();
    assert!(good.validate().is_ok());
    for bad in [
        json!({"title": "x", "tasks": [{"id": "a", "title": "one", "status": "pending"}]}),
        json!({"title": "x", "tasks": [
            {"id": "a", "title": "one", "status": "pending"},
            {"id": "a", "title": "two", "status": "pending"}
        ]}),
        json!({"title": "Check <@U2>", "tasks": [
            {"id": "a", "title": "one", "status": "pending"},
            {"id": "b", "title": "two", "status": "pending"}
        ]}),
        json!({"title": "Use Bearer secret", "tasks": [
            {"id": "a", "title": "one", "status": "pending"},
            {"id": "b", "title": "two", "status": "pending"}
        ]}),
        json!({"title": "x", "channel": "C1", "tasks": [
            {"id": "a", "title": "one", "status": "pending"},
            {"id": "b", "title": "two", "status": "pending"}
        ]}),
    ] {
        let parsed = serde_json::from_value::<PlanSnapshot>(bad);
        assert!(parsed.is_err() || parsed.unwrap().validate().is_err());
    }
    let waiting = crate::plan::body("C1", "100.000001", &good, "waiting", None);
    assert!(!waiting.to_string().contains("Investigate"));
    assert!(
        waiting["blocks"][0]["title"]
            .as_str()
            .unwrap()
            .contains("Waiting")
    );
    let stopped = crate::plan::body("C1", "100.000001", &good, "stopped", Some("200.000001"));
    assert_eq!(stopped["blocks"][0]["title"], "Work stopped");
    assert_eq!(stopped["blocks"][0]["tasks"][0]["status"], "complete");
    assert_eq!(stopped["blocks"][0]["tasks"][1]["status"], "pending");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn native_stop_fences_only_the_requesters_run_and_replays_once(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let mut event = question(10, "U2", "Deep dive");
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let run = p.take(Stage::Read).await?;
    assert_eq!(run.actor, "U2");
    let stopped = queue::native_stop(
        &p.app,
        "T1",
        1,
        "C1",
        &run.root,
        "U2",
        "EvStop1",
        "100.000020",
    )
    .await?;
    assert!(stopped);
    let row: (String, Option<uuid::Uuid>) =
        sqlx::query_as("SELECT stage,token FROM queue_runs WHERE id=$1")
            .bind(run.id)
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(row.0, "cancelled");
    assert!(row.1.is_none());
    // Replay is a no-op and cannot cancel the newer confirmation run.
    assert!(
        !queue::native_stop(
            &p.app,
            "T1",
            1,
            "C1",
            &run.root,
            "U2",
            "EvStop1",
            "100.000020"
        )
        .await?
    );
    let receipt = p.take(Stage::Read).await?;
    assert_eq!(receipt.text, "stop");
    worker::process(&p.app, &receipt).await?;
    p.step(Stage::Send).await?;
    assert!(
        p.slack.sent.lock().unwrap()[0]
            .3
            .starts_with("Stopped your request")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn approval_pause_uses_generic_plan_and_resumes_same_message(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[
        ("update_plan", plan("Handle the confidential change")),
        (
            "linear_create_issue",
            json!({"team":"ENG","title":"Confidential title"}),
        ),
    ]));
    let id = p.ask(1, "U2", "Create a test issue").await?;
    tokio::time::sleep(std::time::Duration::from_millis(650)).await;
    crate::plan::sweep(&p.app).await?;
    {
        let posts = p.slack.plan_posts.lock().unwrap();
        assert_eq!(posts.len(), 1);
        let body = &posts[0];
        assert!(!body.to_string().contains("Confidential"));
        assert!(
            body["blocks"][0]["title"]
                .as_str()
                .unwrap()
                .contains("Waiting")
        );
    }
    let waiting_ts: String = sqlx::query_scalar("SELECT plan_ts FROM queue_plans LIMIT 1")
        .fetch_one(&p.app.db)
        .await?;
    let native = p.slack.native_statuses.lock().unwrap().clone();
    assert!(native.iter().any(|(_, _, state)| state == "suspended"));

    let mut confirm = question(2, "U2", &format!("confirm {id}"));
    confirm.mention = true;
    confirm.ts = "300.000002".into();
    assert!(queue::admit(&p.app, &confirm).await?);
    let read = p.take(Stage::Read).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("The issue was created."));
    worker::process(&p.app, &read).await?;
    if let Some(send) = queue::claim(&p.app).await?
        && send.edit_of.is_some()
    {
        worker::process(&p.app, &send).await?;
    }
    let updates = p.slack.updates.lock().unwrap();
    let plan_updates: Vec<_> = updates
        .iter()
        .filter(|u| u["blocks"][0]["type"] == "plan")
        .collect();
    assert!(!plan_updates.is_empty());
    let last = plan_updates.last().unwrap();
    assert_eq!(last["ts"], waiting_ts);
    assert!(!last.to_string().contains("Confidential"));
    drop(updates);
    assert_eq!(p.slack.plan_posts.lock().unwrap().len(), 1);
    assert!(
        p.slack
            .native_statuses
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, state)| state == "processing")
    );
    Ok(())
}
