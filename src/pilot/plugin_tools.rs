//! SDK-declared tools through the real worker, policy, proposal and Slack path.
use super::*;
use crate::agent::{Catalog, fixture_manifest};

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

/// A second app process on the same database with its own manifest load.
fn instance(p: &Pilot, text: &str) -> Result<App> {
    let mut app = App::new(p.app.db.clone(), fixtures::config())?;
    app.slack = p.slack.clone();
    app.providers = p.providers.clone();
    app.tools = Arc::new(Catalog::parse(text)?);
    Ok(app)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn sdk_tools_keep_host_policy_confirmation_and_revocation_across_instances(
    db: PgPool,
) -> Result<()> {
    let text = fixture_manifest().to_string();
    let mut p = Pilot::new(db).await?;
    p.app.tools = Arc::new(Catalog::parse(&text)?);
    p.connected().await?;

    // Reads run through worker::query with the stored credentials and policy.
    p.providers.choices.lock().unwrap().push_back(batch(&[
        (
            "datadog_recent_errors",
            json!({"query":"timeout","minutes":30}),
        ),
        ("linear_find_issues", json!({"query":"timeout"})),
    ]));
    p.ask(1, "U1", "Investigate timeouts").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let names = offered(&prompts[0]);
        for name in [
            "datadog_recent_errors",
            "linear_find_issues",
            "linear_draft_comment",
        ] {
            assert!(names.iter().any(|n| n == name), "{name}");
        }
        for legacy in ["linear_search_issue_titles", "linear_get_issue"] {
            assert!(!names.iter().any(|n| n == legacy), "{legacy}");
        }
        // The alert summary is an SDK tool now, offered once.
        assert_eq!(
            names
                .iter()
                .filter(|n| *n == "datadog_list_alerting_monitors")
                .count(),
            1
        );
        let system = prompts[0]["messages"][0].to_string();
        assert_eq!(system.matches("- Linear: ").count(), 1);
        assert!(system.contains("Draft a comment only"));
        assert!(!serde_json::to_string(&*prompts)?.contains("fixture-secret"));
    }
    let calls = |p: &Pilot| p.providers.calls.lock().unwrap().clone();
    assert_eq!(
        calls(&p).iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["datadog", "linear"]
    );

    // A declared write is still a draft until the requester confirms it.
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_draft_comment",
        json!({"identifier":"ENG-42","body":"Please review"}),
    )]));
    let id = p.ask(2, "U1", "Comment on ENG-42").await?;
    assert!(
        p.slack
            .sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .3
            .contains("Please review")
    );
    assert_eq!(calls(&p).iter().filter(|c| c.1).count(), 0);
    p.ask(3, "U1", &format!("confirm {id}")).await?;
    assert_eq!(calls(&p).iter().filter(|c| c.1).count(), 1);

    let b = instance(&p, &text)?;
    assert_eq!(b.tools.revision(), p.app.tools.revision());
    p.app = b;
    p.ask(4, "U1", &format!("confirm {id}")).await?;
    assert_eq!(calls(&p).iter().filter(|c| c.1).count(), 1);

    // A job pinned to the old writer grant must stop before prompting.
    let mut event = question(5, "U1", "Comment again");
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    sqlx::query("UPDATE workspace SET linear_writes=false")
        .execute(&p.app.db)
        .await?;
    let before = p.providers.prompts.lock().unwrap().len();
    let count = calls(&p).len();
    let _ = worker::process(&p.app, &job).await;
    assert_eq!(p.providers.prompts.lock().unwrap().len(), before);
    assert_eq!(calls(&p).len(), count);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn bundled_catalog_follows_the_channel_across_replicas(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    p.connected().await?;
    let mut b = App::new(p.app.db.clone(), fixtures::config())?;
    b.providers = p.providers.clone();
    b.slack = p.slack.clone();
    let answer = json!({"finish_reason":"stop","message":{"role":"assistant","content":"Checked the incident."}});
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([answer.clone(), answer.clone(), answer]);
    p.ask(1, "U1", "Check the incident").await?;
    p.app = b;
    p.ask(2, "U1", "What changed?").await?;

    sqlx::query("UPDATE channel_grants SET approved=false WHERE channel='C1' AND plugin_id=$1")
        .bind("linear")
        .execute(&p.app.db)
        .await?;
    p.ask(3, "U1", "Check again").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    assert!(
        prompts[1]["messages"]
            .to_string()
            .contains("Checked the incident.")
    );
    let definitions = |request: &Value| {
        let mut tools = request["tools"].as_array().unwrap().clone();
        tools.sort_by_key(|t| t["function"]["name"].as_str().unwrap().to_owned());
        tools
    };
    assert_eq!(definitions(&prompts[0]), definitions(&prompts[1]));
    let system = |i: usize| {
        prompts[i]["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
    };
    // The host inserts the current minute before the instructions.
    let instructions = |i| system(i).split_once("Only call tools").unwrap().1;
    assert_eq!(instructions(0), instructions(1));
    assert!(instructions(1).contains("- Linear: "));
    assert!(
        offered(&prompts[1])
            .iter()
            .any(|n| n == "linear_add_comment")
    );
    assert!(!instructions(2).contains("- Linear: "));
    assert!(
        !offered(&prompts[2])
            .iter()
            .any(|n| n.starts_with("linear_"))
    );
    assert!(instructions(2).contains("- Datadog: "));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn malformed_batch_cannot_stage_a_write_or_replay_a_read(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let read = (
        "datadog_search_logs",
        json!({"query":"timeout","minutes":30}),
    );
    let draft = (
        "linear_add_comment",
        json!({"identifier":"ENG-42","body":"Please review"}),
    );
    p.providers.choices.lock().unwrap().push_back(batch(&[
        read.clone(),
        draft.clone(),
        ("sentry_list_issues", json!({"minutes":0})),
    ]));
    p.ask(1, "U1", "Check and comment").await?;
    assert!(p.providers.calls.lock().unwrap().is_empty());
    assert!(p.providers.reads.lock().unwrap().is_empty());
    assert!(
        !p.slack
            .sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .3
            .contains("Please review")
    );

    // Main rejects the whole batch. A corrected turn may run each call once.
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(batch(&[read, draft]));
    p.ask(2, "U1", "Retry with valid arguments").await?;
    let calls = p.providers.calls.lock().unwrap();
    assert_eq!(
        *calls,
        [("datadog".into(), false), ("linear".into(), false)]
    );
    Ok(())
}
