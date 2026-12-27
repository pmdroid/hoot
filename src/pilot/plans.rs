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
    sqlx::raw_sql(
        "CREATE FUNCTION plan_age() RETURNS trigger LANGUAGE plpgsql AS
         $$BEGIN NEW.created_at := clock_timestamp()+interval '10 minutes'; RETURN NEW; END$$;
         CREATE TRIGGER plan_age BEFORE INSERT ON queue_plans
           FOR EACH ROW EXECUTE FUNCTION plan_age();",
    )
    .execute(&p.app.db)
    .await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("update_plan", plan("Investigate the build"))]),
        smart_reply("Fast answer"),
    ]);
    p.ask(1, "U2", "Quick question").await?;
    assert!(p.slack.plan_posts.lock().unwrap().is_empty());
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);

    sqlx::raw_sql(
        "CREATE OR REPLACE FUNCTION plan_age() RETURNS trigger LANGUAGE plpgsql AS
         $$BEGIN NEW.created_at := clock_timestamp()-interval '1 second'; RETURN NEW; END$$;",
    )
    .execute(&p.app.db)
    .await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("update_plan", plan("Investigate the slow build"))]),
        smart_reply("Slow answer"),
    ]);
    let mut event = question(2, "U2", "Slow question");
    event.ts = "300.000002".into();
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    let gate = Arc::new(tokio::sync::Notify::new());
    *p.providers.chat_gate.lock().unwrap() = Some(gate.clone());
    let publish = async {
        // Let the first model reply record the plan, then hold the final reply
        // until the publisher has seen the still-active turn.
        gate.notify_one();
        let published = async {
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                loop {
                    let recorded: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT FROM queue_plans WHERE origin_run_id=$1)",
                    )
                    .bind(job.id)
                    .fetch_one(&p.app.db)
                    .await?;
                    if recorded {
                        return Ok::<_, sqlx::Error>(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await??;
            crate::plan::sync(&p.app, job.id, Some(&job), true).await
        }
        .await;
        gate.notify_one();
        published
    };
    let (worked, published) = tokio::join!(worker::process(&p.app, &job), publish);
    worked?;
    published?;
    p.step(Stage::Send).await?;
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
    for title in [
        "Investigate OAuth token refresh",
        "Rotate password and API key credentials",
        "Review secret handling",
    ] {
        let mut snapshot = good.clone();
        snapshot.title = title.into();
        assert!(snapshot.validate().is_ok());
    }
    for title in [
        "token = example",
        "api_key: example",
        "Use sk-or-example",
        "credentials: example",
    ] {
        let mut snapshot = good.clone();
        snapshot.title = title.into();
        assert_eq!(snapshot.validate(), Err("invalid_title"));
    }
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
    worker::reconcile_session_status(&p.app, &run).await;
    worker::process(&p.app, &receipt).await?;
    p.step(Stage::Send).await?;
    assert!(
        p.slack.sent.lock().unwrap()[0]
            .3
            .starts_with("Stopped your request")
    );
    let statuses = p.slack.native_statuses.lock().unwrap().clone();
    let last = statuses.iter().rfind(|(_, root, _)| *root == run.root);
    assert_eq!(last.map(|(_, _, state)| state.as_str()), Some("active"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn approval_pause_uses_generic_plan_and_resumes_same_message(db: PgPool) -> Result<()> {
    let (p, _, log) = super::http::fixture(db).await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[
        ("update_plan", plan("Handle the confidential change")),
        (
            "http_fixture_create",
            json!({"project":"p1","title":"Confidential title"}),
        ),
    ]));
    // The posting gate runs on the wall clock. Keep the new plan inside it for
    // the whole run, however slow, then let it pass.
    sqlx::raw_sql(
        "CREATE FUNCTION hold_plan() RETURNS trigger LANGUAGE plpgsql AS
           $$BEGIN NEW.created_at := clock_timestamp()+interval '10 minutes'; RETURN NEW; END$$;
         CREATE TRIGGER hold_plan BEFORE INSERT ON queue_plans
           FOR EACH ROW EXECUTE FUNCTION hold_plan();",
    )
    .execute(&p.app.db)
    .await?;
    let id = p.ask(1, "U2", "Create a test issue").await?;
    assert!(p.slack.plan_posts.lock().unwrap().is_empty());
    let passed = sqlx::query(
        "UPDATE queue_plans SET created_at=clock_timestamp()-interval '1 second'
         WHERE state='waiting'",
    )
    .execute(&p.app.db)
    .await?;
    assert_eq!(passed.rows_affected(), 1);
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
        .push_back(smart_reply("The item was created."));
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
    assert_eq!(super::http::writes(&log), 1);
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

async fn host_plan_during_real_reads(db: PgPool, terminal: &str) -> Result<()> {
    let (p, _, _) = super::http::fixture(db).await?;
    let gate = Arc::new(tokio::sync::Notify::new());
    *p.providers.issue_detail_gate.lock().unwrap() = Some(gate.clone());
    let list = batch(&[("http_fixture_items", json!({"project":"p1"}))]);
    let detail = batch(&[("http_fixture_detail", json!({"project":"p1","id":"a1"}))]);
    let mut replies = vec![detail, list];
    match terminal {
        "waiting" => replies.extend([
            batch(&[("http_fixture_choose_team", json!({"project":"p1"}))]),
            smart_reply("The work is ready for the requester."),
        ]),
        "failed" => replies.extend(std::iter::repeat_n(
            json!({"finish_reason":"length","message":{"role":"assistant","content":"PLANTED-ERROR"}}),
            12,
        )),
        _ => replies.push(smart_reply("The synthetic incident is understood.")),
    }
    p.providers.choices.lock().unwrap().extend(replies);
    assert!(
        queue::admit(
            &p.app,
            &question(1, "U2", "Investigate the private checkout incident")
        )
        .await?
    );
    let release = async {
        let seen = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                let checking_sources = p
                    .slack
                    .labels
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|label| label == "is checking sources…");
                let published = !p.slack.plan_posts.lock().unwrap().is_empty();
                if checking_sources && published {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        gate.notify_one();
        seen
    };
    let (worked, witnessed) = tokio::join!(p.step(Stage::Read), release);
    worked?;
    witnessed?;
    let sent = p.slack.plan_posts.lock().unwrap()[0].clone();
    assert_eq!(sent["blocks"][0]["title"], "Work progress");
    assert_eq!(
        sent["blocks"][0]["tasks"][1]["title"],
        "Check available sources"
    );
    assert_eq!(sent["blocks"][0]["tasks"][1]["status"], "in_progress");
    assert!(!sent.to_string().contains("private checkout"));
    let state: String = sqlx::query_scalar("SELECT state FROM queue_plans")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(state, terminal);
    if terminal == "waiting" {
        let canceled: bool = sqlx::query_scalar(
            "SELECT r.stage='cancelled' AND r.mcp_ticket IS NULL
             FROM queue_plans p JOIN queue_runs r ON r.id=p.origin_run_id",
        )
        .fetch_one(&p.app.db)
        .await?;
        assert!(
            canceled,
            "the private text fallback needs fresh input, not a running job"
        );
        assert!(
            p.slack
                .ephemerals
                .lock()
                .unwrap()
                .iter()
                .any(|(channel, actor, text)| {
                    channel == "C1"
                        && actor == "U2"
                        && text.contains("Which Queue team should handle this?")
                })
        );
        assert!(p.slack.sent.lock().unwrap().is_empty());
    }
    if terminal == "failed" {
        // The user still receives observed facts, but the checklist must not say
        // the investigation completed when the model could not reach a conclusion.
        p.step(Stage::Send).await?;
        assert!(p.slack.sent.lock().unwrap().iter().any(|(_, _, _, reply)| {
            reply.contains("Partial answer.")
                && reply.contains("couldn't verify a conclusion")
                && !reply.contains("PLANTED-ERROR")
        }));
        assert!(p.slack.updates.lock().unwrap().iter().any(|body| {
            body["blocks"][0]["title"] == "Could not finish"
                && body["blocks"][0]["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["status"] == "error"))
        }));
    }
    let labels = p.slack.labels.lock().unwrap();
    assert_eq!(labels.first().map(String::as_str), Some("is working…"));
    assert_eq!(labels.last().map(String::as_str), Some(""));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn progress_checklist_records_success_without_model_plan(db: PgPool) -> Result<()> {
    host_plan_during_real_reads(db, "done").await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn progress_checklist_records_error_without_model_plan(db: PgPool) -> Result<()> {
    host_plan_during_real_reads(db, "failed").await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn progress_checklist_stops_running_while_waiting_for_clarification(
    db: PgPool,
) -> Result<()> {
    host_plan_during_real_reads(db, "waiting").await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn progress_never_overwrites_the_model_owned_checklist(db: PgPool) -> Result<()> {
    use crate::plan::PlanAck;
    let p = Pilot::new(db).await?;
    assert!(queue::admit(&p.app, &question(1, "U2", "Investigate the build")).await?);
    let job = p.take(Stage::Read).await?;
    let host: PlanSnapshot = serde_json::from_value(json!({"title":"Work progress","tasks":[
        {"id":"hoot_host_request","title":"Review the request","status":"complete"},
        {"id":"hoot_host_response","title":"Prepare the response","status":"in_progress"}
    ]}))?;
    let explicit: PlanSnapshot = serde_json::from_value(plan("Inspect the build"))?;
    assert_eq!(
        crate::plan::record_host(&p.app, &job, &host).await,
        PlanAck::Accepted { revision: 1 }
    );
    assert_eq!(
        crate::plan::record(&p.app, &job, &explicit).await,
        PlanAck::Accepted { revision: 2 }
    );
    assert_eq!(
        crate::plan::record_host(&p.app, &job, &host).await,
        PlanAck::Unchanged { revision: 2 }
    );
    assert_eq!(
        crate::plan::record(&p.app, &job, &host).await,
        PlanAck::Rejected("reserved_task_id")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn progress_native_timeout_retries_once_and_only_caches_confirmation(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    assert!(queue::admit(&p.app, &question(1, "U2", "Pending work")).await?);
    let job = p.take(Stage::Read).await?;
    p.slack.status_timeout_once.store(true, Ordering::Relaxed);
    worker::session_status(&p.app, &job, "processing").await;
    worker::session_status(&p.app, &job, "processing").await;
    {
        let calls = p.slack.native_statuses.lock().unwrap();
        let states: Vec<_> = calls.iter().map(|(_, _, state)| state.as_str()).collect();
        assert_eq!(states, ["processing", "processing"]);
    }
    let confirmed: bool = sqlx::query_scalar("SELECT claim IS NULL FROM slack_thread_status")
        .fetch_one(&p.app.db)
        .await?;
    assert!(confirmed);
    p.slack.reject_status.store(true, Ordering::Relaxed);
    worker::reconcile_session_status(&p.app, &job).await;
    assert_eq!(p.slack.native_statuses.lock().unwrap().len(), 4);
    let confirmed: bool = sqlx::query_scalar("SELECT claim IS NULL FROM slack_thread_status")
        .fetch_one(&p.app.db)
        .await?;
    assert!(!confirmed);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn progress_native_retry_checks_for_a_new_terminal_state(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    assert!(queue::admit(&p.app, &question(1, "U2", "Pending work")).await?);
    let job = p.take(Stage::Read).await?;
    p.slack.status_timeout_once.store(true, Ordering::Relaxed);
    let cancel = async {
        tokio::time::timeout(
            std::time::Duration::from_secs(4),
            p.slack.native_status_changed.notified(),
        )
        .await?;
        sqlx::query(
            "UPDATE queue_runs SET stage='cancelled', token=NULL, lease_until=NULL WHERE id=$1",
        )
        .bind(job.id)
        .execute(&p.app.db)
        .await?;
        Ok::<(), anyhow::Error>(())
    };
    let (_, cancelled) = tokio::join!(worker::session_status(&p.app, &job, "processing"), cancel);
    cancelled?;
    let calls = p.slack.native_statuses.lock().unwrap();
    let states: Vec<_> = calls.iter().map(|(_, _, state)| state.as_str()).collect();
    assert_eq!(states, ["processing", "active"]);
    Ok(())
}
