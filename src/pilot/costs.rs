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
    read_report(p, "/api/workspace/costs").await
}

async fn read_report(p: &Pilot, path: &str) -> Result<Value> {
    let mut request = Request::get(path).body(Body::empty())?;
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

    // A channel may have its own monthly limit.
    let limit = json!({"month_micros":1_000_000});
    assert_eq!(admin_post(&p, &path, limit).await?, StatusCode::OK);
    let own = crate::costs::remaining(&p.app, &job).await?;
    assert_eq!(own, Some(750_000));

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
    let own = crate::costs::remaining(&p.app, &job).await?;
    assert_eq!(own, Some(1_000_000));
    let free = json!({"month_micros":0});
    assert_eq!(admin_post(&p, &path, free).await?, StatusCode::OK);
    let own = crate::costs::remaining(&p.app, &job).await?;
    assert_eq!(own, None);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn monthly_reservations_serialize_and_keep_the_original_day(db: PgPool) -> Result<()> {
    use crate::costs::{remaining, reserve_image};
    let p = Pilot::fresh(db).await?;
    assert!(queue::admit(&p.app, &question(1, "U2", "Hello")).await?);
    let job = p.take(Stage::Read).await?;
    assert_eq!(remaining(&p.app, &job).await?, None);
    let path = "/api/workspace/costs";
    assert_eq!(
        admin_post(
            &p,
            path,
            json!({"revision":0,"channel_month_micros":1_000_000})
        )
        .await?,
        StatusCode::OK
    );
    let (a, b) = tokio::join!(
        reserve_image(&p.app, &job, 600_000),
        reserve_image(&p.app, &job, 600_000)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let hold = a.or(b)?;
    assert_eq!(remaining(&p.app, &job).await?, Some(400_000));
    assert_eq!(costs(&p).await?["channels"][0]["reserved_micros"], 600_000);
    hold.finish(&p.app, Some(120_000)).await;
    assert_eq!(remaining(&p.app, &job).await?, Some(880_000));
    let outstanding = reserve_image(&p.app, &job, 880_000).await?;
    assert_eq!(remaining(&p.app, &job).await?, Some(0));
    sqlx::query("UPDATE channel_costs SET day=day-40")
        .execute(&p.app.db)
        .await?;
    sqlx::query("UPDATE channel_cost_holds SET day=day-40")
        .execute(&p.app.db)
        .await?;
    assert_eq!(remaining(&p.app, &job).await?, Some(1_000_000));
    outstanding.finish(&p.app, Some(700_000)).await;
    assert_eq!(remaining(&p.app, &job).await?, Some(1_000_000));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT micros FROM channel_costs")
            .fetch_one(&p.app.db)
            .await?,
        820_000
    );
    let _cancelled = reserve_image(&p.app, &job, 999_999).await?;
    assert_eq!(remaining(&p.app, &job).await?, Some(1));
    let override_path = format!("/api/channels/{}/budget", job.channel);
    assert_eq!(
        admin_post(&p, &override_path, json!({"month_micros":0})).await?,
        StatusCode::OK
    );
    assert_eq!(remaining(&p.app, &job).await?, None);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn budgets_need_an_admin_a_valid_value_and_the_current_revision(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    let path = "/api/workspace/costs";
    let budget = json!({"revision":0,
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
    assert_eq!(
        costs(&p).await?["budget"]["channel_month_micros"],
        50_000_000
    );
    let unknown = json!({"month_micros":null});
    assert_eq!(
        admin_post(&p, "/api/channels/CNONE/budget", unknown).await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_keeps_the_hold_and_other_channels_stay_independent(db: PgPool) -> Result<()> {
    use crate::costs::{Insufficient, chat, embed, remaining};
    let p = Pilot::fresh(db).await?;
    assert!(queue::admit(&p.app, &question(1, "U2", "Hello")).await?);
    let job = p.take(Stage::Read).await?;
    let mut second = job.clone();
    second.channel = "COTHER".into();
    sqlx::query("UPDATE workspace SET channel_month_micros=1000000")
        .execute(&p.app.db)
        .await?;
    let mut request = crate::providers::openrouter::routing();
    request["model"] = json!(job.model);
    request["max_tokens"] = json!(64000);
    request["messages"] = json!([{"role":"user","content":"Hello"}]);
    *p.providers.chat_gate.lock().unwrap() = Some(Arc::default());
    // Cancel only after the fake provider has seen the request.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::select! {
            _ = chat(&p.app,&job,"fixture",&request) => panic!("did not block in provider"),
            _ = async {
                while p.providers.arrived_at.lock().unwrap().is_empty() {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            } => {}
        }
    })
    .await?;
    *p.providers.chat_gate.lock().unwrap() = None;
    assert!(remaining(&p.app, &job).await?.unwrap() < 80);
    assert_eq!(remaining(&p.app, &second).await?, Some(1_000_000));
    assert!(
        chat(&p.app, &job, "fixture", &request)
            .await
            .unwrap_err()
            .is::<Insufficient>()
    );
    let input = json!({"input":["demo"],"provider":{"max_price":{"request":"0","prompt":"1"}}});
    assert!(
        embed(&p.app, &job, "fixture", &input)
            .await
            .unwrap_err()
            .is::<Insufficient>()
    );
    assert_eq!(p.providers.arrived_at.lock().unwrap().len(), 1);
    // An admin can fund new calls without releasing an ambiguous dispatch.
    sqlx::query("UPDATE workspace SET channel_month_micros=2000000")
        .execute(&p.app.db)
        .await?;
    let before = remaining(&p.app, &job).await?.unwrap();
    chat(&p.app, &job, "fixture", &request).await?;
    assert_eq!(remaining(&p.app, &job).await?, Some(before - 1000));
    let prompts = p.providers.prompts.lock().unwrap();
    assert!(prompts[0]["max_tokens"].as_u64().unwrap() < 64000);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn overage_pauses_paid_work_but_an_admin_can_still_opt_out(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    sqlx::query("UPDATE channel_settings SET reply_mode='smart'")
        .execute(&p.app.db)
        .await?;
    sqlx::query("UPDATE workspace SET channel_month_micros=1000000")
        .execute(&p.app.db)
        .await?;
    assert!(queue::admit(&p.app, &question(2, "U1", "stop reading this channel")).await?);
    let job = p.take(Stage::Read).await?;
    let hold = crate::costs::reserve_image(&p.app, &job, 500).await?;
    hold.finish(&p.app, Some(750)).await;
    let view = costs(&p).await?;
    assert_eq!(view["channels"][0]["month_micros"], 750);
    assert_eq!(view["channels"][0]["overage"], true);
    assert_eq!(crate::costs::remaining(&p.app, &job).await?, Some(0));
    assert!(crate::costs::reserve_image(&p.app, &job, 1).await.is_err());
    worker::process(&p.app, &job).await?;
    assert_eq!(workspace(&p.app).await?.reply_mode, "mentions");
    assert!(p.providers.arrived_at.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn dashboard_usage_is_limited_to_two_utc_windows_and_the_current_workspace(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    sqlx::query(
        "INSERT INTO channel_costs (team_id,generation,channel,day,questions,requests,micros)
         SELECT $1::text,$2::bigint+generation,'C123',(now() AT TIME ZONE 'UTC')::date - age,1,2,4300
         FROM (VALUES (0,0),(0,59),(0,60),(1,0)) d(generation,age)",
    )
    .bind(&p.app.config.team_id)
    .bind(p.app.config.generation)
    .execute(&p.app.db)
    .await?;
    let mut request = Request::get("/api/workspace/usage").body(Body::empty())?;
    request
        .headers_mut()
        .extend(crate::auth::test_headers(&p.app, "U2").await);
    let denied = web::router(p.app.clone()).oneshot(request).await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let report = read_report(&p, "/api/workspace/usage").await?;
    let days = report["days"].as_array().unwrap();
    assert_eq!(days.len(), 2);
    assert_eq!(days[0]["day"], report["today"]);
    assert_eq!(days[0]["questions"], 1);
    assert_eq!(days[0]["requests"], 2);
    assert_eq!(days[0]["micros"], 4300);
    assert_eq!(report["activity"]["users"], 0);

    assert!(queue::admit(&p.app, &question(1, "U2", "Private message")).await?);
    sqlx::query("UPDATE queue_runs SET admitted=true WHERE actor='U2'")
        .execute(&p.app.db)
        .await?;
    let usage = read_report(&p, "/api/workspace/usage").await?;
    let activity = &usage["activity"];
    assert_eq!(activity["users"], 1);
    assert_eq!(activity["by_channel"], json!({"C1":1}));
    let feed = read_report(&p, "/api/workspace/activity").await?;
    assert_eq!(feed["events"][0]["channel"], "C1");
    assert!(!feed.to_string().contains("U2"));
    assert!(!feed.to_string().contains("Private message"));
    *p.slack.channel_members.lock().unwrap() = Some(vec![]);
    let hidden = read_report(&p, "/api/workspace/activity").await?;
    assert_eq!(hidden["events"], json!([]));
    assert_eq!(activity["hourly"].as_array().unwrap().len(), 24);
    assert_eq!(activity["hourly"][0], 1);
    assert!(activity["last"]["C1"].is_string());
    assert!(!usage.to_string().contains("U2"));
    assert!(!usage.to_string().contains("Private message"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn recall_dashboard_enforces_scope_and_counts_runs_once(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    let path = "/api/workspace/recall?days=7&background=false";
    let mut request = Request::get(path).body(Body::empty())?;
    request
        .headers_mut()
        .extend(crate::auth::test_headers(&p.app, "U2").await);
    assert_eq!(
        web::router(p.app.clone()).oneshot(request).await?.status(),
        StatusCode::FORBIDDEN
    );
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([smart_reply("Hello")]);
    assert!(queue::admit(&p.app, &question(1, "U2", "What is new?")).await?);
    let job = p.take(Stage::Read).await?;
    job.metrics.action(
        "github".into(),
        "github_get_pull_request_private",
        false,
        "ok",
    );
    worker::process(&p.app, &job).await?;
    p.step(Stage::Send).await?;
    let usage = read_report(&p, "/api/workspace/usage").await?;
    let week = &usage["insights"]["periods"]["7"];
    assert_eq!(week["total"]["users"], 1, "{week}");
    assert_eq!(week["channels"]["C1"]["successes"], 1);
    assert!(week["total"]["average_ms"].is_number());
    assert_eq!(week["apps"]["github"]["calls"], 1);
    assert!(!usage.to_string().contains("participant"));
    assert!(!usage.to_string().contains("U2"));
    let events = read_report(&p, "/api/workspace/activity").await?;
    assert_eq!(events["events"][0]["action"]["kind"], "pull_request");
    let channel = read_report(&p, "/api/channels/C1/activity").await?;
    assert_eq!(
        channel["groups"][0]["requests"][0]["action"]["app"],
        "github"
    );
    let sample: Value = sqlx::query_scalar("SELECT sample FROM recall_metrics WHERE run_id=$1")
        .bind(job.id)
        .fetch_one(&p.app.db)
        .await?;
    assert!(!sample.to_string().contains("private"));
    assert!(!sample.to_string().contains("What is new?"));
    assert!(!sample.to_string().contains("U2"));
    let report = read_report(&p, path).await?;
    assert_eq!(report["current"]["runs"], 1, "{report}");
    assert_eq!(report["current"]["tools"][0]["eligible"], 1);
    assert_eq!(report["groups"][0]["runs"], 1);
    assert_eq!(report["daily"].as_array().unwrap().len(), 7);
    assert_eq!(
        read_report(&p, &format!("{path}&channel=C999")).await?["current"]["runs"],
        0
    );
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT delivered FROM recall_metrics WHERE run_id=$1")
            .bind(job.id)
            .fetch_one(&p.app.db)
            .await?
    );
    // A person can ask on several days. Prior periods and other scopes
    // must not inflate the distinct count or the error rate.
    sqlx::query("INSERT INTO recall_metrics(run_id,team_id,generation,channel,scope_revision,epoch,recorded_at,background,delivered,sample)
      SELECT gen_random_uuid(),team_id,generation,channel,scope_revision+(age=3)::int,epoch,
        now()-age*interval '1 day',false,false,
        jsonb_set(sample,'{actions,0,outcome}',to_jsonb('error'::text))
      FROM recall_metrics CROSS JOIN unnest(ARRAY[1,3,8,35]) age WHERE run_id=$1")
      .bind(job.id).execute(&p.app.db).await?;
    let usage = read_report(&p, "/api/workspace/usage").await?;
    let periods = &usage["insights"]["periods"];
    assert_eq!(periods["1"]["total"]["runs"], 1);
    assert_eq!(periods["7"]["total"]["users"], 1);
    assert_eq!(periods["7"]["total"]["runs"], 2);
    assert_eq!(periods["7"]["total"]["previous"], 1);
    assert_eq!(periods["7"]["apps"]["github"]["errors"], 1);
    assert_eq!(periods["30"]["total"]["runs"], 3);
    Ok(())
}
