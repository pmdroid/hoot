use super::*;

#[sqlx::test(migrations = "./migrations")]
async fn independent_review_through_worker_uses_isolated_model_and_no_mutations(
    db: PgPool,
) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    p.connected().await?;
    let mut config = fixtures::config();
    config.review_model = Some("other/chat".into());
    p.app.config = Arc::new(config);
    p.providers.choices.lock().unwrap().extend([
        batch(&[("independent_review", json!({
            "kind":"plan",
            "objective":"Review the proposed change.",
            "claims":[{"id":"scope","text":"AUTHOR-CLAIM","source_ids":[]}],
        }))]),
        smart_reply(r#"{"checks":["Check the boundary"]}"#),
        smart_reply(r#"{"findings":[{"claim_id":"scope","assessment":"unverified","reason":"No source","source_ids":[]}],"open_questions":[]}"#),
        smart_reply("Review found missing evidence."),
    ]);
    p.ask(1, "U2", "PLANTED-THREAD-TEXT").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let review: Vec<_> = prompts
        .iter()
        .filter(|r| r["model"] == "other/chat")
        .collect();
    assert_eq!(review.len(), 2);
    for request in &review {
        assert!(request.get("tools").is_none());
        assert!(!request.to_string().contains("PLANTED-THREAD-TEXT"));
        assert!(!request.to_string().contains("fixture-secret"));
    }
    assert!(!review[0].to_string().contains("AUTHOR-CLAIM"));
    assert!(review[1].to_string().contains("AUTHOR-CLAIM"));
    assert!(prompts.last().unwrap().to_string().contains("reviewed"));
    assert!(!p.providers.completed.load(Ordering::Relaxed));
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    Ok(())
}
