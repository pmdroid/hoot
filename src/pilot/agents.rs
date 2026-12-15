//! Confirmed cloud agent runs through the real dashboard, worker, proposal,
//! policy and Slack path. The fixture plugin plans every request and the fake
//! provider records it, so no test starts a paid run.
use super::*;
use crate::agent::{Catalog, agent_fixture_manifest};
use crate::agents::LaunchError;

const PATH: &str = "/api/apps/setup/agent_fixture";
const KEY: &str = "fixture-secret-agent-0001";
const START: &str = "agent_fixture_start_task";
const STATUS: &str = "agent_fixture_task_status";
const PROMPT: &str = "Fix the failing checkout test.";

async fn pilot(db: PgPool) -> Result<Pilot> {
    let mut p = Pilot::new(db).await?;
    p.app.tools = Arc::new(Catalog::parse(&agent_fixture_manifest().to_string())?);
    p.app.setup = Arc::new(crate::agents::fixture_setup());
    Ok(p)
}

/// One dashboard request through the real router, any status.
async fn send(
    p: &Pilot,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<(StatusCode, Value)> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
    req.headers_mut().extend(p.headers.clone());
    let res = web::router(p.app.clone()).oneshot(req).await?;
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 64 * 1024).await?;
    assert!(!String::from_utf8_lossy(&bytes).contains("fixture-secret"));
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

/// Save the shared Apps form. `key` replaces the stored key; `None` keeps it.
async fn save(p: &Pilot, key: Option<&str>, channel: &str) -> Result<(StatusCode, Value)> {
    let (_, current) = send(p, "GET", PATH, None).await?;
    let mut body = json!({
        "revision": current["settings"]["revision"],
        "schema_revision": current["setup"]["revision"],
        "auth": "agent_fixture_key",
        "values": {"repository":"acme/shop","expiresOn":"2999-12-31","channel":channel},
    });
    if let Some(key) = key {
        body["credentials"] = json!({"action":"replace","fields":{"api_key":key}});
    }
    send(p, "POST", &format!("{PATH}/save"), Some(body)).await
}

async fn connect(p: &Pilot, key: Option<&str>) -> Result<Value> {
    let (status, saved) = save(p, key, "C1").await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    Ok(saved)
}

async fn disconnect(p: &Pilot) -> Result<()> {
    let (_, current) = send(p, "GET", PATH, None).await?;
    let (status, body) = send(
        p,
        "POST",
        &format!("{PATH}/disconnect"),
        Some(json!({"revision": current["settings"]["revision"]})),
    )
    .await?;
    assert!(status.is_success(), "{status} {body}");
    Ok(())
}

/// Channel grants the saved binding derived, as (operation, target, revision).
async fn grants(p: &Pilot) -> Result<Vec<(String, Value, i64)>> {
    Ok(sqlx::query_as(
        "SELECT operation,resource,connection_revision FROM channel_grants
         WHERE plugin_id='agent_fixture' AND approved ORDER BY operation",
    )
    .fetch_all(&p.app.db)
    .await?)
}

/// Tool names offered in the most recent model request.
fn offered(p: &Pilot) -> Vec<String> {
    let prompts = p.providers.prompts.lock().unwrap();
    prompts.last().unwrap()["tools"]
        .as_array()
        .map(|t| {
            t.iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn last_post(p: &Pilot) -> String {
    p.slack.sent.lock().unwrap().last().unwrap().3.clone()
}

fn starts(p: &Pilot) -> usize {
    p.providers.agent_starts.lock().unwrap().len()
}

/// Nothing the host produced may carry the key: Slack, model input, rows.
async fn assert_no_key(p: &Pilot) -> Result<()> {
    for (_, _, _, text) in p.slack.sent.lock().unwrap().iter() {
        assert!(!text.contains(KEY), "{text}");
    }
    let prompts = Value::from(p.providers.prompts.lock().unwrap().clone()).to_string();
    assert!(!prompts.contains(KEY));
    let rows: Vec<String> = sqlx::query_scalar("SELECT row_to_json(t)::text FROM agent_tasks t")
        .fetch_all(&p.app.db)
        .await?;
    assert!(rows.iter().all(|r| !r.contains(KEY)));
    Ok(())
}

async fn propose(p: &Pilot, n: u32) -> Result<uuid::Uuid> {
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(batch(&[(START, json!({ "prompt": PROMPT }))]));
    p.ask(
        n,
        "U1",
        "Please start a cloud agent task to fix the checkout test",
    )
    .await
}

#[derive(sqlx::FromRow, Debug)]
struct Task {
    remote_id: Option<String>,
    status: String,
    actor: String,
    credential_revision: i64,
    summary: String,
}

async fn tasks(p: &Pilot) -> Result<Vec<Task>> {
    Ok(sqlx::query_as(
        "SELECT remote_id,status,actor,credential_revision,summary FROM agent_tasks ORDER BY created_at",
    )
    .fetch_all(&p.app.db)
    .await?)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn confirmed_launch_runs_once_and_status_stays_in_the_thread(db: PgPool) -> Result<()> {
    let p = pilot(db).await?;
    // Default off: no connection, no tools and no guidance.
    p.ask(1, "U1", "What happened?").await?;
    assert!(!offered(&p).iter().any(|n| n.starts_with("agent_fixture")));

    // The shared Apps form saves the key write-only and binds the channel.
    let saved = connect(&p, Some(KEY)).await?;
    assert_eq!(saved["settings"]["credentials"]["agent_fixture_key"], true);
    assert_eq!(saved["settings"]["values"]["channel"], "C1");
    let bound = grants(&p).await?;
    assert_eq!(bound.len(), 2);
    assert_eq!(bound[0].0, "read");
    assert_eq!(bound[1].0, "write");
    assert_eq!(bound[1].1, json!({"target":"acme/shop"}));

    // The proposal shows provider, destination, target, prompt, effects, cost.
    let proposal = propose(&p, 2).await?;
    assert!(offered(&p).iter().any(|n| n == START));
    let text = last_post(&p);
    for part in [
        "Start a billable Agent fixture cloud agent task",
        "Destination: POST https://agents.example/v1/tasks",
        "Target: acme/shop",
        PROMPT,
        "Side effects: The agent may push a branch",
        "bills this run",
        // The stable request ID is in the body, but shown as a label.
        "\"client_task_id\":\"(Hoot request ID)\"",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    assert_eq!(starts(&p), 0);

    // Only the requester can confirm, only once, even when delivered again.
    let confirm = format!("confirm {proposal}");
    p.ask(3, "U2", &confirm).await?;
    assert_eq!(starts(&p), 0);
    p.ask(4, "U1", &confirm).await?;
    p.ask(5, "U1", &confirm).await?;
    assert_eq!(starts(&p), 1);
    // The approval's request ID is the row ID, the Idempotency-Key and the
    // client task ID the plugin put in the confirmed body.
    let task = {
        let launched = p.providers.agent_starts.lock().unwrap();
        let (idempotency, key, body) = &launched[0];
        assert!(uuid::Uuid::parse_str(idempotency).is_ok());
        assert_eq!(key, KEY);
        assert_eq!(
            *body,
            json!({"client_task_id":idempotency,"instructions":PROMPT,
                "repository":"acme/shop","auto_pr":false})
        );
        idempotency.clone()
    };
    assert!(p.slack.sent.lock().unwrap().iter().any(|m| {
        m.3.contains(&format!("Started Agent fixture task {task} on acme/shop"))
    }));
    let rows = tasks(&p).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].remote_id.as_deref(), Some(task.as_str()));
    let ids: Value = sqlx::query_scalar("SELECT remote_ids FROM agent_tasks")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(ids, json!({"task":task,"run":"run-1"}));
    assert_eq!(rows[0].status, "queued");
    assert_eq!(rows[0].actor, "U1");
    assert!(rows[0].credential_revision > 0);

    // The latest task in this thread, read with the key, bounded and cleaned.
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(batch(&[(STATUS, json!({}))]));
    p.ask(6, "U1", "How is the agent task going?").await?;
    assert_eq!(
        *p.providers.agent_reads.lock().unwrap(),
        [(
            KEY.to_owned(),
            format!("/v1/tasks/{task}/runs/run-1 /v1/tasks/{task}/runs/run-1/items")
        )]
    );
    let rows = tasks(&p).await?;
    assert_eq!(rows[0].status, "completed");
    assert!(rows[0].summary.starts_with("Fixed it."));
    assert!(rows[0].summary.contains("[redacted]"));
    assert!(!rows[0].summary.contains('\u{7}'));

    // Another member of the thread is not a Hoot admin: no agent tools.
    p.ask(7, "U2", "Start another agent task").await?;
    assert!(!offered(&p).iter().any(|n| n.starts_with("agent_fixture")));

    // Another thread never sees this thread's task.
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(batch(&[(STATUS, json!({ "task_id": task }))]));
    let mut other = question(8, "U1", &format!("Status of {task}?"));
    other.root = other.ts.clone();
    other.mention = true;
    assert!(queue::admit(&p.app, &other).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    assert_eq!(p.providers.agent_reads.lock().unwrap().len(), 1);

    // Grants follow the channel's current scope on every replica and vanish
    // while the channel is paused.
    sqlx::query("UPDATE channel_settings SET scope_revision=scope_revision+1 WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    let current: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_grants g JOIN channel_settings c
         USING (team_id,generation,channel,scope_revision) WHERE g.plugin_id='agent_fixture'",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(current, 2);
    sqlx::query("UPDATE channel_settings SET active=false WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    assert!(grants(&p).await?.is_empty());
    assert_no_key(&p).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn stale_approvals_rotation_removal_and_ambiguous_launches_never_start_twice(
    db: PgPool,
) -> Result<()> {
    let p = pilot(db).await?;
    // A connection must bind a channel Hoot is approved for.
    let (status, _) = save(&p, Some(KEY), "C0INACTIVE1").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(grants(&p).await?.is_empty());

    connect(&p, Some(KEY)).await?;
    let stale = propose(&p, 1).await?;
    // Rotation after the proposal invalidates it. Nothing is sent.
    connect(&p, Some("fixture-secret-agent-0002")).await?;
    p.ask(2, "U1", &format!("confirm {stale}")).await?;
    assert!(last_post(&p).contains("No Agent fixture task was started"));
    assert_eq!(starts(&p), 0);
    assert!(tasks(&p).await?.is_empty());

    // An ambiguous launch is recorded and never retried.
    let ambiguous = propose(&p, 3).await?;
    *p.providers.agent_failure.lock().unwrap() = Some(LaunchError::Unknown);
    let confirm = format!("confirm {ambiguous}");
    p.ask(4, "U1", &confirm).await?;
    assert!(last_post(&p).contains("won’t retry this launch"));
    p.ask(5, "U1", &confirm).await?;
    assert_eq!(starts(&p), 1);
    let rows = tasks(&p).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "unknown");
    assert!(rows[0].remote_id.is_none());

    // A rejected launch proves nothing started.
    let rejected = propose(&p, 6).await?;
    *p.providers.agent_failure.lock().unwrap() = Some(LaunchError::Rejected);
    p.ask(7, "U1", &format!("confirm {rejected}")).await?;
    assert!(last_post(&p).contains("refused the request"));
    assert_eq!(tasks(&p).await?[1].status, "rejected");

    // Removal takes effect without a restart: no tools, no pending launch.
    let pending = propose(&p, 8).await?;
    *p.providers.agent_failure.lock().unwrap() = None;
    disconnect(&p).await?;
    assert!(grants(&p).await?.is_empty());
    p.ask(9, "U1", &format!("confirm {pending}")).await?;
    assert!(last_post(&p).contains("No Agent fixture task was started"));
    assert_eq!(starts(&p), 2);
    p.ask(10, "U1", "Start an agent task").await?;
    assert!(!offered(&p).iter().any(|n| n.starts_with("agent_fixture")));
    // Losing admin access works the same way.
    connect(&p, Some(KEY)).await?;
    let demoted = propose(&p, 11).await?;
    sqlx::query("DELETE FROM dashboard_owner")
        .execute(&p.app.db)
        .await?;
    p.ask(12, "U1", &format!("confirm {demoted}")).await?;
    assert_eq!(starts(&p), 2);
    assert_no_key(&p).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_launches_of_one_proposal_send_one_request(db: PgPool) -> Result<()> {
    let p = pilot(db).await?;
    connect(&p, Some(KEY)).await?;
    let proposal = propose(&p, 1).await?;
    let stored: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(proposal)
        .fetch_one(&p.app.db)
        .await?;
    let crate::tools::Action::AgentStart(start) = serde_json::from_value(stored["action"].clone())?
    else {
        panic!("not an agent proposal: {stored}");
    };
    // Two replicas handle the same approval at once, as after a redelivery.
    let mut event = question(2, "U1", &format!("confirm {proposal}"));
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    let other = instance(&p)?;
    let (left, right) = tokio::join!(
        crate::agents::launch(&p.app, &job, proposal, &start, &stored["target"]),
        crate::agents::launch(&other, &job, proposal, &start, &stored["target"]),
    );
    let replies = [left?, right?];
    assert_eq!(starts(&p), 1);
    assert_eq!(
        replies
            .iter()
            .filter(|r| r.contains("already used"))
            .count(),
        1
    );
    assert_eq!(tasks(&p).await?.len(), 1);
    Ok(())
}

/// A second app process on the same database.
fn instance(p: &Pilot) -> Result<App> {
    let mut app = App::new(p.app.db.clone(), fixtures::config())?;
    app.slack = p.slack.clone();
    app.providers = p.providers.clone();
    app.tools = p.app.tools.clone();
    app.setup = p.app.setup.clone();
    Ok(app)
}
