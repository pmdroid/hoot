use super::*;

#[sqlx::test(migrations = "./migrations")]
async fn the_council_reviews_a_draft_with_the_chat_model_and_no_tools(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "ask_council",
            json!({"goal":"Stop the timeouts.","draft":"AUTHOR-DRAFT: raise the pool."}),
        )]),
        smart_reply("FEEDBACK one"),
        smart_reply("FEEDBACK two"),
        smart_reply("FEEDBACK three"),
        smart_reply("Raise the pool, then watch it."),
    ]);
    p.ask(1, "U2", "PLANTED-THREAD-TEXT").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert!(prompts[0]["tools"].to_string().contains("ask_council"));
    assert_eq!(prompts.len(), 5);
    for request in &prompts[1..4] {
        assert_eq!(request["model"], prompts[0]["model"]);
        assert!(request.get("tools").is_none());
        let request = request.to_string();
        assert!(request.contains("AUTHOR-DRAFT"));
        assert!(!request.contains("PLANTED-THREAD-TEXT") && !request.contains("fixture-secret"));
    }
    let last = prompts[4].to_string();
    for part in ["critic", "fact_checker", "alternatives", "FEEDBACK three"] {
        assert!(last.contains(part), "{part}");
    }
    assert!(!p.providers.completed.load(Ordering::Relaxed));
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn council_settings_require_admin_and_exact_revision(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let mut config = fixtures::config();
    config.council_model = Some("other/chat".into());
    p.app.config = Arc::new(config);
    let path = "/api/settings/council";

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
    assert_eq!(current["council"]["mode"], "off");
    assert_eq!(current["council"]["effective_model"], Value::Null);
    assert!(
        crate::council::model_for(&p.app, "google/flash")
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
    for model in ["unknown/not-listed"] {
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
    assert_eq!(saved["council"]["effective_model"], "other/chat");
    let restored = p
        .post(
            path,
            json!({"revision":saved["revision"], "mode":"inherit"}),
        )
        .await?;
    assert_eq!(restored["council"]["mode"], "inherit");
    assert_eq!(restored["council"]["effective_model"], "other/chat");
    Ok(())
}
