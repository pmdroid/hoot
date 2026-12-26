//! What a channel spends, and what it may spend.
use super::*;

async fn admin_post(p: &Pilot, path: &str, body: Value) -> Result<StatusCode> {
    let mut request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?;
    request.headers_mut().extend(p.headers.clone());
    Ok(web::router(p.app.clone()).oneshot(request).await?.status())
}

async fn costs(p: &Pilot) -> Result<Value> {
    let mut request = Request::get("/api/workspace/costs").body(Body::empty())?;
    request.headers_mut().extend(p.headers.clone());
    let reply = web::router(p.app.clone()).oneshot(request).await?;
    assert_eq!(reply.status(), StatusCode::OK);
    Ok(serde_json::from_slice(
        &to_bytes(reply.into_body(), 1 << 20).await?,
    )?)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_channel_pays_for_its_questions_until_its_month_is_used_up(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    *p.providers.next_cost.lock().unwrap() = Some(0.25);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([smart_reply("First answer")]);
    assert!(queue::admit(&p.app, &question(1, "U2", "What is new?")).await?);
    let job = p.take(Stage::Read).await?;
    worker::process(&p.app, &job).await?;
    p.step(Stage::Send).await?;
    let view = costs(&p).await?;
    let row = &view["channels"][0];
    assert_eq!(row["month_micros"], 250_000);
    assert_eq!(
        (&row["questions"], &row["unpriced"]),
        (&json!(1), &json!(0))
    );
    let channel = row["channel"].as_str().unwrap().to_owned();
    let path = format!("/api/channels/{channel}/budget");

    // A question can cost less in one channel than in the workspace.
    let limit = json!({"question_micros":2_000_000,"month_micros":1_000_000});
    assert_eq!(admin_post(&p, &path, limit).await?, StatusCode::OK);
    let own = crate::costs::allowance(&p.app, &job).await?;
    assert_eq!((own.question, own.left), (2_000_000, Some(750_000)));

    // Used up: a mention gets one line, no model call is made.
    sqlx::query("UPDATE channel_costs SET micros=1000000")
        .execute(&p.app.db)
        .await?;
    let before = p.providers.prompts.lock().unwrap().len();
    p.ask(2, "U2", "And now?").await?;
    assert_eq!(p.providers.prompts.lock().unwrap().len(), before);
    let last = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(last.contains("used its Hoot budget for this month"));
    // A message that did not call Hoot stays without an answer.
    let mut event = question(3, "U2", "And later?");
    event.ts = "300.000003".into();
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let mut job = p.take(Stage::Read).await?;
    job.mention = false;
    let sent = p.slack.sent.lock().unwrap().len();
    worker::process(&p.app, &job).await?;
    assert_eq!(p.providers.prompts.lock().unwrap().len(), before);
    assert_eq!(p.slack.sent.lock().unwrap().len(), sent);

    // Last month does not count, and "no limit" wins over the workspace.
    sqlx::query("UPDATE channel_costs SET day=day - 40")
        .execute(&p.app.db)
        .await?;
    let own = crate::costs::allowance(&p.app, &job).await?;
    assert_eq!(own.left, Some(1_000_000));
    let free = json!({"question_micros":null,"month_micros":0});
    assert_eq!(admin_post(&p, &path, free).await?, StatusCode::OK);
    let own = crate::costs::allowance(&p.app, &job).await?;
    assert_eq!((own.question, own.left), (5_000_000, None));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_question_has_no_limit_until_an_admin_sets_one(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    let budget = costs(&p).await?["budget"].clone();
    for key in ["question_micros", "question_secs", "question_turns"] {
        assert!(budget[key].is_null(), "{key}");
    }
    let set = json!({"revision":0,"question_micros":null,"question_secs":null,
        "question_turns":50,"channel_month_micros":null});
    assert_eq!(
        admin_post(&p, "/api/workspace/costs", set).await?,
        StatusCode::OK
    );
    assert_eq!(costs(&p).await?["budget"]["question_turns"], 50);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn budgets_need_an_admin_a_valid_value_and_the_current_revision(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    let path = "/api/workspace/costs";
    let budget = json!({"revision":0,"question_micros":10_000_000,"question_secs":600,
        "channel_month_micros":50_000_000});
    let member = crate::auth::test_headers(&p.app, "U2").await;
    for method in ["GET", "POST"] {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(budget.to_string()))?;
        request.headers_mut().extend(member.clone());
        let status = web::router(p.app.clone()).oneshot(request).await?.status();
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    for (key, value) in [
        ("question_micros", json!(1)),
        ("question_secs", json!(3600)),
        ("channel_month_micros", json!(0)),
    ] {
        let mut wrong = budget.clone();
        wrong[key] = value;
        assert_eq!(admin_post(&p, path, wrong).await?, StatusCode::BAD_REQUEST);
    }
    assert_eq!(admin_post(&p, path, budget.clone()).await?, StatusCode::OK);
    assert_eq!(admin_post(&p, path, budget).await?, StatusCode::CONFLICT);
    assert_eq!(costs(&p).await?["budget"]["question_secs"], 600);
    let unknown = json!({"question_micros":null,"month_micros":null});
    assert_eq!(
        admin_post(&p, "/api/channels/CNONE/budget", unknown).await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}
