use super::*;

#[sqlx::test(migrations = "./migrations")]
async fn a_requested_review_asks_three_reviewers_with_the_chat_model_and_no_tools(
    db: PgPool,
) -> Result<()> {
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
    p.ask(
        1,
        "U2",
        "Ask the council to review the plan. PLANTED-THREAD-TEXT",
    )
    .await?;
    assert_eq!(billed(&p).await?, (1, 5));
    let prompts = p.providers.prompts.lock().unwrap();
    assert!(prompts[0]["tools"].to_string().contains("ask_council"));
    assert_eq!(prompts.len(), 5);
    for request in &prompts[1..4] {
        assert!(reviewer(request));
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

async fn billed(p: &Pilot) -> Result<(i64, i64)> {
    Ok(
        sqlx::query_as("SELECT sum(questions)::bigint,sum(requests)::bigint FROM channel_costs")
            .fetch_one(&p.app.db)
            .await?,
    )
}

fn reviewer(prompt: &Value) -> bool {
    prompt["messages"][0]["content"]
        .to_string()
        .contains("You review a colleague's draft")
}

#[sqlx::test(migrations = "./migrations")]
async fn an_ordinary_plan_is_answered_without_a_review(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().push_back(smart_reply(
        "Plan: raise the pool to 40, then watch errors.",
    ));
    p.ask(1, "U2", "Plan how to stop the checkout timeouts")
        .await?;
    assert_eq!(billed(&p).await?, (1, 1));
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    let system = prompts[0]["messages"][0]["content"].to_string();
    let tool = prompts[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "ask_council")
        .unwrap()["function"]["description"]
        .as_str()
        .unwrap();
    for rule in [
        "only when the requester asks for a review, a second opinion or the council, or before delegating work to Paws.",
        "Otherwise give a plan, recommendation, root cause or research answer directly.",
        "alone in its turn.",
    ] {
        assert!(system.contains(rule) && tool.contains(rule), "{rule}");
    }
    assert!(!tool.contains("on your own"));
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_council_turned_off_sends_no_review(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    sqlx::query("UPDATE workspace SET council_model=''")
        .execute(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "ask_council",
            json!({"goal":"Stop the timeouts.","draft":"Raise the pool."}),
        )]),
        smart_reply("Raise the pool, then watch it."),
    ]);
    p.ask(1, "U2", "Ask the council to review the plan").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert!(!prompts[0]["tools"].to_string().contains("ask_council"));
    assert!(!prompts.iter().any(reviewer));
    assert!(
        !prompts
            .last()
            .unwrap()
            .to_string()
            .contains("\"status\":\"reviewed\"")
    );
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
