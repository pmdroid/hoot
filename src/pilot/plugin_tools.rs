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
    // The test-only `signals` source has no setup: install its planner and
    // grant it to C1 directly, as an admin's approval would.
    let payload = crate::broker::bundled_source("signals")
        .unwrap()
        .source
        .as_bytes();
    sqlx::query(
        "WITH fixture AS (
            INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
            VALUES ('T1','signals',encode(sha256($1),'hex'),$1,'fixture','1','embedded',true,'{}')
            RETURNING team_id,plugin_id,digest)
         INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'enabled' FROM fixture",
    )
    .bind(payload)
    .execute(&p.app.db)
    .await?;
    sqlx::query(
        "INSERT INTO channel_grants (team_id, generation, channel, scope_revision, plugin_id,
             connection_id, operation, resource, capabilities, connection_revision, approved)
         SELECT team_id, generation, channel, scope_revision, 'signals', 'shared', 'read',
             '{}', '{signals}', 1, true
         FROM channel_settings WHERE channel = 'C1'",
    )
    .execute(&p.app.db)
    .await?;

    // Reads run through worker::query with the stored credentials and policy.
    p.providers.choices.lock().unwrap().push_back(batch(&[
        (
            "signals_recent_errors",
            json!({"query":"timeout","minutes":30}),
        ),
        ("linear_find_issues", json!({"query":"timeout"})),
    ]));
    p.ask(1, "U1", "Investigate timeouts").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let names = offered(&prompts[0]);
        assert!(!names.contains(&"discover_tools".to_owned()));
        for name in ["signals_recent_errors", "linear_find_issues"] {
            assert!(names.iter().any(|n| n == name), "{name}");
        }
        for legacy in ["linear_search_issue_titles", "linear_get_issue"] {
            assert!(!names.iter().any(|n| n == legacy), "{legacy}");
        }
        assert!(names.iter().any(|n| n == "linear_draft_comment"));
        assert_eq!(
            names
                .iter()
                .filter(|n| *n == "signals_list_alerting_monitors")
                .count(),
            1
        );
        let system = prompts[0]["messages"][0].to_string();
        assert_eq!(system.matches("- Linear: ").count(), 1);
        assert!(system.contains("Draft a comment only"));
        assert!(!serde_json::to_string(&*prompts)?.contains("fixture-secret"));
    }
    let calls = |p: &Pilot| p.providers.calls.lock().unwrap().clone();
    // The signals fixture runs locally; only Linear reaches a provider.
    assert_eq!(
        calls(&p).iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["linear"]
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
async fn bundled_guides_load_without_provider_reads(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("load_skill", json!({"id":"linear/linear"}))]),
        smart_reply("Done."),
    ]);
    p.ask(1, "U1", "Check the incident").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    let guide = json!(include_str!("../../plugins/linear/SKILL.md")).to_string();
    assert!(!prompts[0].to_string().contains(&guide));
    assert!(prompts[1].to_string().contains(&guide));
    assert!(p.providers.reads.lock().unwrap().is_empty());
    assert!(p.providers.calls.lock().unwrap().is_empty());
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
    assert!(instructions(1).contains("- linear/linear: "));
    // Linear operations wait for their guide; the loader stays available.
    let second = offered(&prompts[1]);
    assert!(second.iter().any(|n| n == "load_skill"));
    assert!(!second.iter().any(|n| n == "linear_add_comment"));
    assert!(!instructions(2).contains("- linear/linear: "));
    assert!(
        !offered(&prompts[2])
            .iter()
            .any(|n| n.starts_with("linear_"))
    );
    assert!(instructions(2).contains("- sentry/sentry: "));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn malformed_batch_cannot_stage_a_write_or_replay_a_read(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let read = ("sentry_list_issues", json!({"minutes":30}));
    let draft = (
        "linear_add_comment",
        json!({"identifier":"ENG-42","body":"Please review"}),
    );
    let mut invalid = batch(&[
        read.clone(),
        draft.clone(),
        ("sentry_list_issues", json!({"minutes":0})),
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
    p.ask(1, "U1", "Check and comment").await?;
    assert_eq!(p.providers.reads.lock().unwrap().len(), 1);
    let prompts = p.providers.prompts.lock().unwrap();
    // The first request loads the guides the batch needs.
    let replay = prompts[2]["messages"].to_string();
    assert!(replay.contains("batch_skipped"));
    assert!(!replay.contains("Please review"));
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    let calls = p.providers.calls.lock().unwrap();
    assert_eq!(*calls, [("linear".into(), false)]);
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
            ("sentry_list_issues", json!({"minutes":1})),
            ("sentry_list_issues", json!({"minutes":2})),
        ]);
        first["message"]["tool_calls"][1]["id"] = json!("lookup-2");
        choices.push_back(first);
        // The Sentry guide load spends one of the 50 calls.
        for n in 3..=49 {
            let mut read = batch(&[("sentry_list_issues", json!({"minutes":n}))]);
            read["message"]["tool_calls"][0]["id"] = json!(format!("lookup-{n}"));
            choices.push_back(read);
        }
        choices.push_back(batch(&[("hoot_list_connections", json!({}))]));
    }
    p.ask(1, "U1", "Deep dive into timeouts").await?;
    assert_eq!(p.providers.reads.lock().unwrap().len(), 49);
    assert!(p.providers.calls.lock().unwrap().is_empty());
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 50);
    assert!(offered(&prompts[49]).is_empty());
    assert!(prompts[49].to_string().contains("Timeout"));
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), 1);
    let answer = &posts[0].3;
    assert!(answer.contains("Partial answer") && answer.contains("sentry_list_issues"));
    assert!(!answer.contains("Sentry #17"));
    assert!(!answer.contains("OpenRouter") && !answer.contains("admin"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn repeated_draft_is_previewed_once_and_never_committed(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let draft = batch(&[(
        "linear_add_comment",
        json!({"identifier":"ENG-42","body":"Please review"}),
    )]);
    let mut repeat = draft.clone();
    repeat["message"]["tool_calls"][0]["id"] = json!("second");
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([draft, repeat.clone(), repeat]);
    p.ask(1, "U1", "Comment on ENG-42").await?;
    assert_eq!(
        *p.providers.calls.lock().unwrap(),
        [("linear".into(), false)]
    );
    let posts = p.slack.sent.lock().unwrap();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].3.contains("Please review"));
    let prompts = p.providers.prompts.lock().unwrap();
    // The guide, then the draft. No synthesis or duplicate before approval.
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts
            .iter()
            .all(|p| !p.to_string().contains("Please review"))
    );
    Ok(())
}
