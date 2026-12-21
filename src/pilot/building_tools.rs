use super::*;

fn offers(request: &Value, name: &str) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == name))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn quick_check_and_wait_through_worker_follow_the_channel_permission(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;

    // Off by default: the run may pause, and is never offered a quick check.
    p.providers.choices.lock().unwrap().extend([
        batch(&[("wait", json!({"seconds":1}))]),
        smart_reply("Still deploying."),
    ]);
    let started = std::time::Instant::now();
    let run = p
        .ask(1, "U2", "Check the deployment again in a moment")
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
    let decisions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE run_id=$1 AND operation='QuickCheck'",
    )
    .bind(run)
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(decisions, 0);

    // An admin turned the channel permission on: the check runs in the jail,
    // its result returns as data and the decision is audited with the run.
    sqlx::query("UPDATE channel_settings SET quick_checks=true")
        .execute(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "check_run",
            json!({"script":"return input.a * input.b","input":"{\"a\":6,\"b\":7}"}),
        )]),
        smart_reply("It is 42."),
    ]);
    let run = p.ask(2, "U2", "Multiply the two counts").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(prompts[first..].iter().any(|r| offers(r, "check_run")));
        let last = prompts.last().unwrap().to_string();
        assert!(last.contains(r#"\"ok\":true"#), "{last}");
        assert!(last.contains(r#"\"value\":42"#), "{last}");
        assert!(last.contains("Untrusted data produced by the script"));
    }
    let decision: (String, String, String) = sqlx::query_as(
        "SELECT action,reason,actor FROM audit_log WHERE run_id=$1 AND operation='QuickCheck'",
    )
    .bind(run)
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(
        decision,
        ("access.allow".into(), "quick_checks_on".into(), "U2".into())
    );
    assert_eq!(p.slack.sent.lock().unwrap().len(), 2);
    Ok(())
}
