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

#[sqlx::test(migrations = "./migrations")]
async fn independent_review_workspace_ui_writes_require_admin_and_exact_revision(
    db: PgPool,
) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let mut config = fixtures::config();
    config.review_model = Some("other/chat".into());
    p.app.config = Arc::new(config);
    let path = "/api/settings/independent-review";

    let rev = workspace(&p.app).await?.revision;
    let member = crate::auth::test_headers(&p.app, "U2").await;
    let mut denied = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"revision":rev,"mode":"off"}).to_string()))?;
    denied.headers_mut().extend(member);
    assert_eq!(
        web::router(p.app.clone()).oneshot(denied).await?.status(),
        StatusCode::FORBIDDEN
    );
    let mut no_csrf = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"revision":rev,"mode":"off"}).to_string()))?;
    no_csrf.headers_mut().extend(p.headers.clone());
    no_csrf.headers_mut().remove("x-csrf-token");
    assert_eq!(
        web::router(p.app.clone()).oneshot(no_csrf).await?.status(),
        StatusCode::FORBIDDEN
    );
    let current = p.post(path, json!({"revision":rev, "mode":"off"})).await?;
    assert_eq!(current["independent_review"]["mode"], "off");
    assert_eq!(
        current["independent_review"]["effective_model"],
        Value::Null
    );
    assert!(
        crate::review::model_for(&p.app, "google/flash")
            .await?
            .is_none()
    );

    let mut stale = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"revision":rev,"mode":"inherit"}).to_string(),
        ))?;
    stale.headers_mut().extend(p.headers.clone());
    assert_eq!(
        web::router(p.app.clone()).oneshot(stale).await?.status(),
        StatusCode::CONFLICT
    );
    let rev = current["revision"].as_i64().unwrap();
    for model in ["google/flash", "unknown/not-listed"] {
        let mut invalid = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"revision":rev,"mode":"selected","model":model}).to_string(),
            ))?;
        invalid.headers_mut().extend(p.headers.clone());
        assert_eq!(
            web::router(p.app.clone()).oneshot(invalid).await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    let saved = p
        .post(
            path,
            json!({"revision":rev, "mode":"selected", "model":"other/chat"}),
        )
        .await?;
    assert_eq!(saved["independent_review"]["effective_model"], "other/chat");
    assert!(
        crate::review::model_for(&p.app, "other/chat")
            .await?
            .is_none()
    );
    let restored = p
        .post(
            path,
            json!({"revision":saved["revision"], "mode":"inherit"}),
        )
        .await?;
    assert_eq!(restored["independent_review"]["mode"], "inherit");
    assert_eq!(
        restored["independent_review"]["effective_model"],
        "other/chat"
    );
    Ok(())
}
