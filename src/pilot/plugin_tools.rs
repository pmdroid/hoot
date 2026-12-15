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
        for legacy in ["linear_search_issues", "linear_issue"] {
            assert!(!names.iter().any(|n| n == legacy), "{legacy}");
        }
        // The alert summary is an SDK tool now, offered once.
        assert_eq!(names.iter().filter(|n| *n == "datadog_monitors").count(), 1);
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

    // Another instance builds from the same revision. Writes are turned off
    // after instance A admitted the question, and B processes the job.
    let b = instance(&p, &text)?;
    assert_eq!(b.tools.revision(), p.app.tools.revision());
    let mut event = question(4, "U1", "Comment again");
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    sqlx::query("UPDATE workspace SET linear_writes=false")
        .execute(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_draft_comment",
        json!({"identifier":"ENG-42","body":"Again"}),
    )]));
    let before = calls(&p).len();
    // The model asks for a tool this run did not offer. The batch is
    // rejected whether or not the worker reports it as an error.
    let _ = worker::process(&b, &job).await;
    let prompt = p.providers.prompts.lock().unwrap().last().unwrap().clone();
    let names = offered(&prompt);
    assert!(names.iter().any(|n| n == "linear_find_issues"));
    assert!(!names.iter().any(|n| n == "linear_draft_comment"));
    assert!(!prompt.to_string().contains("Draft a comment only"));
    assert_eq!(calls(&p).len(), before);
    Ok(())
}
