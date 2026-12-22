//! SDK-declared tools through the real worker, policy, proposal and Slack path.
use super::*;

fn offered(prompt: &Value) -> Vec<String> {
    prompt["tools"]
        .as_array()
        .map(|t| {
            t.iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn sdk_tools_keep_host_policy_and_revocation_across_instances(db: PgPool) -> Result<()> {
    let (mut p, replica, requests) = super::http::fixture(db).await?;
    super::http::choose(&p, "http_fixture_items", json!({"project":"p1"}));
    p.ask(1, "U1", "List checkout items").await?;
    let before = requests.lock().unwrap().len();
    assert!(before > 0);

    p.app = replica;
    super::http::choose(&p, "http_fixture_items", json!({"project":"p1"}));
    p.ask(2, "U1", "Check again").await?;
    assert!(requests.lock().unwrap().len() > before);

    let mut event = question(5, "U1", "Check once more");
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    sqlx::query(
        "UPDATE channel_grants SET approved=false WHERE channel='C1' AND plugin_id='http_fixture'",
    )
    .execute(&p.app.db)
    .await?;
    let before = requests.lock().unwrap().len();
    worker::process(&p.app, &job).await?;
    assert_eq!(requests.lock().unwrap().len(), before);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn malformed_batch_cannot_stage_a_write_or_replay_a_read(db: PgPool) -> Result<()> {
    let (p, _, log) = super::http::fixture(db).await?;
    let read = ("http_fixture_items", json!({"project":"p1"}));
    let draft = (
        "http_fixture_create",
        json!({"project":"p1","title":"Please review"}),
    );
    // The third call is missing its required item id.
    let mut invalid = batch(&[
        read.clone(),
        draft.clone(),
        ("http_fixture_detail", json!({"project":"p1"})),
    ]);
    for (i, call) in invalid["message"]["tool_calls"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        call["id"] = json!(format!("bad-{i}"));
    }
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([invalid, batch(&[read, draft])]);
    p.ask(1, "U1", "Check and add an item").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let replay = prompts[1]["messages"].to_string();
    assert!(replay.contains("batch_skipped"));
    assert!(!replay.contains("Please review"));
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    // Only the valid batch's read reached the service; the write waits as a draft.
    let requests = log.lock().unwrap().clone();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|r| r.starts_with("/v1/projects/p1/items?"))
    );
    assert_eq!(super::http::writes(&log), 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn fifty_calls_and_a_refused_extra_call_produce_one_slack_answer(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    {
        let mut choices = p.providers.choices.lock().unwrap();
        *p.providers.effort.lock().unwrap() = Some("DEEP".into());
        // Classification now uses one request. Batch two reads so all
        // 50 still fit alongside classification and the reserved answer.
        let mut first = batch(&[
            ("linear_list_open_issues", json!({"team":"T1"})),
            ("linear_list_open_issues", json!({"team":"T2"})),
        ]);
        first["message"]["tool_calls"][1]["id"] = json!("lookup-2");
        choices.push_back(first);
        // The Linear guide load spends one of the 50 calls.
        for n in 3..=49 {
            let mut read = batch(&[("linear_list_open_issues", json!({"team":format!("T{n}")}))]);
            read["message"]["tool_calls"][0]["id"] = json!(format!("lookup-{n}"));
            choices.push_back(read);
        }
        choices.push_back(batch(&[("hoot_list_connections", json!({}))]));
    }
    p.ask(1, "U1", "Deep dive into timeouts").await?;
    assert_eq!(p.providers.reads.lock().unwrap().len(), 49);
    // Every call was a Linear read; the refused extra call reached no provider.
    assert!(
        (p.providers.calls.lock().unwrap().iter())
            .all(|(provider, write)| provider == "linear" && !write)
    );
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 50);
    assert!(offered(&prompts[49]).is_empty());
    assert!(prompts[49].to_string().contains("Timeout"));
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), 1);
    let answer = &posts[0].3;
    assert!(answer.contains("Partial answer") && answer.contains("linear_list_open_issues"));
    assert!(!answer.contains("OpenRouter") && !answer.contains("admin"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn repeated_draft_is_previewed_once_and_never_committed(db: PgPool) -> Result<()> {
    let (p, _, log) = super::http::fixture(db).await?;
    let draft = batch(&[(
        "http_fixture_create",
        json!({"project":"p1","title":"Please review"}),
    )]);
    let mut repeat = draft.clone();
    repeat["message"]["tool_calls"][0]["id"] = json!("second");
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([draft, repeat.clone(), repeat]);
    p.ask(1, "U1", "Create an item").await?;
    assert!(log.lock().unwrap().is_empty());
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].3.contains("Please review"));
    let prompts = p.providers.prompts.lock().unwrap();
    // Only the draft. No synthesis or duplicate before approval.
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts
            .iter()
            .all(|p| !p.to_string().contains("Please review"))
    );
    Ok(())
}
