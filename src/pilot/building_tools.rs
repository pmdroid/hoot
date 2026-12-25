use super::*;

fn offers(request: &Value, name: &str) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == name))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn wait_works_and_a_retired_quick_check_never_runs(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;

    // The run may pause, and is never offered a quick check.
    p.providers.choices.lock().unwrap().extend([
        batch(&[("wait", json!({"seconds":1}))]),
        smart_reply("Still deploying."),
    ]);
    let started = std::time::Instant::now();
    p.ask(1, "U2", "Check the deployment again in a moment")
        .await?;
    assert!(started.elapsed() >= std::time::Duration::from_secs(1));
    let first = {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(prompts.iter().any(|r| offers(r, "wait")));
        assert!(!prompts.iter().any(|r| offers(r, "check_run")));
        let last = prompts.last().unwrap().to_string();
        assert!(last.contains(r#"{\"waited_seconds\":1}"#), "{last}");
        prompts.len()
    };

    // A channel saved with the retired Quick checks switch on offers nothing
    // more, and a model that still calls check_run is refused before any
    // dispatch: no script runs and no QuickCheck decision is recorded.
    sqlx::query("UPDATE channel_settings SET quick_checks=true")
        .execute(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "check_run",
            json!({"script":"return input.a * input.b","input":"{\"a\":6,\"b\":7}"}),
        )]),
        smart_reply("I can't run calculations here, so I worked it out by hand: 42."),
    ]);
    p.ask(2, "U2", "Multiply the two counts").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(!prompts[first..].iter().any(|r| offers(r, "check_run")));
        let last = prompts.last().unwrap().to_string();
        assert!(!last.contains(r#"\"value\":42"#), "{last}");
        assert!(!last.contains("Untrusted data produced by the script"));
    }
    let decisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE operation='QuickCheck'")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(decisions, 0);
    assert_eq!(p.slack.sent.lock().unwrap().len(), 2);
    Ok(())
}
