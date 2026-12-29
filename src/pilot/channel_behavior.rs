use super::*;
use crate::auth;
use axum::http::Method;

async fn call(
    app: &App,
    headers: &HeaderMap,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value, HeaderMap) {
    let mut req = Request::builder().method(method).uri(path);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let mut req = req
        .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
        .unwrap();
    req.headers_mut().extend(headers.clone());
    let response = web::router(app.clone()).oneshot(req).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value, headers)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn debug_transcripts_require_a_recorded_public_reply_a_channel_member_and_admin_access(
    db: PgPool,
) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let admin = auth::test_headers(&p.app, "U1").await;
    let member = auth::test_headers(&p.app, "U2").await;
    let activity = "/api/channels/C1/activity";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Earlier answer"));
    let prior = p.ask(1, "U2", "Earlier question").await?;
    let older = format!("{activity}/{prior}/transcript");
    assert_eq!(
        call(&p.app, &admin, Method::GET, &older, None).await.0,
        StatusCode::NOT_FOUND
    );
    let mut config = fixtures::config();
    config.debug_transcripts = true;
    p.app.config = Arc::new(config);
    assert_eq!(
        call(&p.app, &admin, Method::GET, &older, None).await.0,
        StatusCode::NOT_FOUND
    );
    p.providers.choices.lock().unwrap().extend([
        batch(&[("tool_search", json!({"query":"private_argument_marker"}))]),
        smart_reply("Here is the answer."),
    ]);
    let run = p.ask(2, "U2", "Which tools?\npassword=planted").await?;
    let path = format!("{activity}/{run}/transcript");
    let (status, list, _) = call(&p.app, &admin, Method::GET, activity, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["groups"][0]["requests"][0]["transcript"], true);
    assert!(!list.to_string().contains("Which tools?"));
    let (_, list, _) = call(&p.app, &member, Method::GET, activity, None).await;
    assert_eq!(list["groups"][0]["requests"][0]["transcript"], false);
    assert_eq!(
        call(&p.app, &member, Method::GET, &path, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, data, headers) = call(&p.app, &admin, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(data["question"], "Which tools?\n[redacted]");
    assert_eq!(data["answer"], "Here is the answer.");
    assert_eq!(data["tools"][0]["tool"], "tool_search");
    assert!(data["tools"][0]["outcome"].is_string());
    assert!(!data.to_string().contains("private_argument_marker"));
    *p.slack.channel_members.lock().unwrap() = Some(Default::default());
    assert_ne!(
        call(&p.app, &admin, Method::GET, &path, None).await.0,
        StatusCode::OK
    );
    *p.slack.channel_members.lock().unwrap() = None;
    p.app.config = Arc::new(fixtures::config());
    assert_eq!(
        call(&p.app, &admin, Method::GET, &path, None).await.0,
        StatusCode::NOT_FOUND
    );
    let mut config = fixtures::config();
    config.debug_transcripts = true;
    p.app.config = Arc::new(config);
    let mut db = p.app.db.acquire().await?;
    crate::queue::history::forget_channel(&p.app, &mut db, "C1").await?;
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT debug_transcript IS NULL FROM queue_runs WHERE id=$1"
        )
        .bind(run)
        .fetch_one(&mut *db)
        .await?
    );
    drop(db);
    assert_eq!(
        call(&p.app, &admin, Method::GET, &path, None).await.0,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_behavior_http_roundtrip_and_locks(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let u1 = auth::test_headers(&p.app, "U1").await;
    let u2 = auth::test_headers(&p.app, "U2").await;
    let (status, list, _) = call(&p.app, &u1, Method::GET, "/api/channels", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["channels"][0]["id"], "C1");
    assert_eq!(list["channels"][0]["locks"]["mode"], false);
    for (active, count) in [(true, 1), (false, 0)] {
        let path = format!("/api/channels?q=C1&active={active}&limit=1");
        let (status, filtered, _) = call(&p.app, &u2, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{filtered}");
        assert_eq!(filtered["total"], count);
        assert_eq!(filtered["channels"].as_array().unwrap().len(), count);
        assert!(filtered["next_cursor"].is_null());
    }
    let (status, detail, _) = call(&p.app, &u2, Method::GET, "/api/channels/C1", None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let rev = detail["behavior_revision"].as_i64().unwrap();
    let secret = "member guidance marker alpha-913";
    let (status, saved, _) = call(
        &p.app,
        &u2,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": rev, "instructions": secret})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["instructions"], secret);
    assert_eq!(saved["behavior_revision"], rev + 1);
    // Ciphertext only at rest; neither channel row nor audit contains text.
    let raw: String = sqlx::query_scalar(
        "SELECT coalesce(encode(channel_instructions,'escape'),'') || '|' ||
                coalesce((SELECT string_agg(array_to_string(changed_fields,','),',') FROM channel_behavior_audit WHERE channel='C1'),'')
         FROM channel_settings WHERE channel='C1'",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert!(!raw.contains(secret));
    // Reject a forged channel ID without leaking details.
    let (status, forged, _) = call(&p.app, &u2, Method::GET, "/api/channels/C999", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(forged.get("name").is_none());
    // Admin can lock only instructions.
    let admin_rev = saved["behavior_revision"].as_i64().unwrap();
    let (status, locked, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": admin_rev, "locks": {"instructions": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{locked}");
    assert_eq!(locked["locks"]["instructions"], true);
    assert_eq!(locked["locks"]["mode"], false);
    let locked_rev = locked["behavior_revision"].as_i64().unwrap();
    let (status, denied, _) = call(
        &p.app,
        &u2,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": locked_rev, "instructions": "override"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    // Stale revision rejected; unchanged save does not increment.
    let (status, stale, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": rev, "mode": "mentions"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    let (status, same, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": locked_rev})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same["behavior_revision"], locked_rev);
    // Workspace guidance is admin-only to edit and encrypted at rest.
    let (status, _, _) = call(
        &p.app,
        &u2,
        Method::POST,
        "/api/workspace/guidance",
        Some(json!({"revision": 1, "instructions": "workspace marker beta-117"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, ws, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/workspace/guidance",
        Some(json!({"revision": 1, "instructions": "workspace marker beta-117"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ws}");
    assert_eq!(ws["instructions"], "workspace marker beta-117");
    assert_eq!(ws["revision"], 2);
    let raw: String = sqlx::query_scalar(
        "SELECT coalesce(encode(workspace_instructions,'escape'),'') FROM workspace",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert!(!raw.contains("beta-117"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn slack_unlocked_member_guidance_requires_same_person(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let channel_mode = || {
        sqlx::query_scalar::<_, String>(
            "SELECT reply_mode FROM channel_settings
             WHERE team_id='T1' AND generation=1 AND channel='C1'",
        )
        .fetch_one(&p.app.db)
    };
    for (actor, is_admin) in [("U1", true), ("U2", false), ("U3", false)] {
        let eligible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM dashboard_owner WHERE team_id='T1' AND actor=$1
             UNION ALL SELECT 1 FROM dashboard_admin WHERE team_id='T1' AND actor=$1)",
        )
        .bind(actor)
        .fetch_one(&p.app.db)
        .await?;
        assert_eq!(eligible, is_admin, "incorrect role fixture for {actor}");
    }
    let mode = || {
        batch(&[(
            "slack_set_response_mode",
            json!({"mode": "threads", "instructions": "Use calm concise updates"}),
        )])
    };
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Only an admin can change settings."));
    let denied = p.ask(1, "U2", "Please set channel guidance").await?;
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(denied)
            .fetch_one(&p.app.db)
            .await?
    );
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let tools = prompts.last().unwrap()["tools"].as_array().unwrap();
        assert!(
            !tools
                .iter()
                .any(|t| t["function"]["name"] == "slack_set_response_mode")
        );
        assert!(
            tools
                .iter()
                .any(|t| t["function"]["name"] == "schedule_thread")
        );
    }

    p.configure(json!({"provider":"openrouter","model":"other/chat"}))
        .await?;
    let seeded = sqlx::query(
        "UPDATE channel_settings SET reply_mode='smart'
         WHERE team_id='T1' AND generation=1 AND channel='C1'",
    )
    .execute(&p.app.db)
    .await?;
    assert_eq!(seeded.rows_affected(), 1);
    assert_eq!(channel_mode().await?, "smart");
    p.ask(2, "U2", "stop reading this channel").await?;
    p.ask(3, "U2", "quiet").await?;
    assert_eq!(channel_mode().await?, "smart");
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT coalesce(bool_or(muted),false) FROM queue_threads")
            .fetch_one(&p.app.db)
            .await?
    );
    p.ask(4, "U1", "stop reading this channel").await?;
    assert_eq!(channel_mode().await?, "mentions");
    p.configure(json!({"provider":"openrouter","model":"google/flash"}))
        .await?;
    let seeded = sqlx::query(
        "UPDATE channel_settings SET reply_mode='threads'
         WHERE team_id='T1' AND generation=1 AND channel='C1'",
    )
    .execute(&p.app.db)
    .await?;
    assert_eq!(seeded.rows_affected(), 1);
    assert_eq!(channel_mode().await?, "threads");

    sqlx::query(
        "INSERT INTO dashboard_admin(team_id, actor, name) VALUES ('T1','U2','Test admin')",
    )
    .execute(&p.app.db)
    .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([mode(), smart_reply("Draft only")]);
    let draft = p.ask(5, "U2", "Please set channel guidance").await?;
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(draft)
            .fetch_one(&p.app.db)
            .await?
    );

    sqlx::query("DELETE FROM dashboard_admin WHERE team_id='T1' AND actor='U2'")
        .execute(&p.app.db)
        .await?;
    p.ask(6, "U2", &format!("confirm {draft}")).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT channel_instructions IS NOT NULL FROM channel_settings WHERE channel='C1'"
        )
        .fetch_one(&p.app.db)
        .await?
    );

    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([mode(), smart_reply("Draft only")]);
    let id = p.ask(7, "U1", "Please set channel guidance").await?;
    p.ask(8, "U3", &format!("confirm {id}")).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT channel_instructions IS NOT NULL FROM channel_settings WHERE channel='C1'"
        )
        .fetch_one(&p.app.db)
        .await?
    );
    p.ask(9, "U1", &format!("confirm {id}")).await?;
    let detail = call(
        &p.app,
        &auth::test_headers(&p.app, "U1").await,
        Method::GET,
        "/api/channels/C1",
        None,
    )
    .await
    .1;
    assert_eq!(detail["instructions"], "Use calm concise updates");
    let raw: String = sqlx::query_scalar("SELECT coalesce(encode(channel_instructions,'escape'),'') FROM channel_settings WHERE channel='C1'")
        .fetch_one(&p.app.db).await?;
    assert!(!raw.contains("calm concise"));
    Ok(())
}

/// One rule decides who may change a channel's mode. A member who is not a
/// Hoot admin gets the same refusal in the dashboard and in Slack for the same
/// change, and an admin succeeds in both.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_mode_changes_need_an_admin_in_dashboard_and_slack(db: PgPool) -> Result<()> {
    const DENIED: &str = crate::channels::MODE_ADMIN_ONLY;
    let p = Pilot::new(db).await?;
    let admin = auth::test_headers(&p.app, "U1").await;
    let member = auth::test_headers(&p.app, "U2").await;
    for (actor, is_admin) in [("U1", true), ("U2", false)] {
        let mut db = p.app.db.acquire().await?;
        assert_eq!(
            crate::channels::may_change_mode(&mut db, "T1", actor).await?,
            is_admin,
            "incorrect role fixture for {actor}"
        );
    }
    // A text-only route makes Slack use its fixed commands, with no model call.
    p.configure(json!({"provider":"openrouter","model":"other/chat"}))
        .await?;
    let mode = || {
        sqlx::query_scalar::<_, String>(
            "SELECT reply_mode FROM channel_settings
             WHERE team_id='T1' AND generation=1 AND channel='C1'",
        )
        .fetch_one(&p.app.db)
    };
    let seed = async |next: &str| -> Result<()> {
        let seeded = sqlx::query(
            "UPDATE channel_settings SET reply_mode=$1
             WHERE team_id='T1' AND generation=1 AND channel='C1'",
        )
        .bind(next)
        .execute(&p.app.db)
        .await?;
        assert_eq!(seeded.rows_affected(), 1);
        Ok(())
    };
    let save = async |headers: &HeaderMap, change: Value| {
        let detail = call(&p.app, headers, Method::GET, "/api/channels/C1", None)
            .await
            .1;
        let mut body = change;
        body["revision"] = detail["behavior_revision"].clone();
        let (status, saved, _) = call(
            &p.app,
            headers,
            Method::POST,
            "/api/channels/C1/behavior",
            Some(body),
        )
        .await;
        (status, saved)
    };
    let slack_answer = async |id: uuid::Uuid| -> Result<String> {
        Ok(
            sqlx::query_scalar("SELECT coalesce(answer,'') FROM queue_runs WHERE id=$1")
                .bind(id)
                .fetch_one(&p.app.db)
                .await?,
        )
    };

    // The dashboard tells each viewer the truth before they try. The channel
    // has no stored mode lock, and the member still cannot change the mode.
    let (status, seen, _) = call(&p.app, &member, Method::GET, "/api/channels/C1", None).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert_eq!(seen["locks"]["mode"], false);
    assert_eq!(seen["is_admin"], false);
    assert_eq!(seen["can_edit_mode"], false);
    assert_eq!(seen["capabilities"]["edit_mode"], false);
    assert_eq!(seen["capabilities"]["stop_reading"], false);
    assert_eq!(seen["can_edit_instructions"], true);
    let (status, seen, _) = call(&p.app, &admin, Method::GET, "/api/channels/C1", None).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert_eq!(seen["can_edit_mode"], true);
    assert_eq!(seen["capabilities"]["edit_mode"], true);
    assert_eq!(seen["capabilities"]["stop_reading"], true);
    let (status, list, _) = call(&p.app, &member, Method::GET, "/api/channels", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["channels"][0]["can_edit_mode"], false);

    // Switch to Mentions (stop reading): refused for the member in both places.
    seed("smart").await?;
    let (status, refused) = save(&member, json!({"mode": "mentions"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"], DENIED);
    assert_eq!(mode().await?, "smart");
    let asked = p.ask(1, "U2", "stop reading this channel").await?;
    assert_eq!(slack_answer(asked).await?, DENIED);
    assert_eq!(mode().await?, "smart");

    // Switch to Smart: refused for the member in both places.
    seed("mentions").await?;
    let (status, refused) = save(&member, json!({"mode": "smart"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"], DENIED);
    let asked = p.ask(2, "U2", "follow this channel").await?;
    let answer = slack_answer(asked).await?;
    assert!(answer.contains("A Hoot admin"), "{answer}");
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(asked)
            .fetch_one(&p.app.db)
            .await?
    );
    p.ask(3, "U2", &format!("confirm {asked}")).await?;
    assert_eq!(mode().await?, "mentions");

    // The sleep window is saved with the mode and follows the same rule. The
    // member can still edit unlocked channel instructions.
    let (status, refused) = save(&member, json!({"sleep_after_seconds": 3600})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"], DENIED);
    let (status, refused) = save(
        &member,
        json!({"mode": "smart", "instructions": "member note"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, saved) = save(&member, json!({"instructions": "member note"})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["instructions"], "member note");
    assert_eq!(saved["mode"], "mentions");
    assert_eq!(saved["sleep_after_seconds"], seen["sleep_after_seconds"]);
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT array_to_string(changed_fields,',') FROM channel_behavior_audit
         WHERE channel='C1' ORDER BY revision",
    )
    .fetch_all(&p.app.db)
    .await?;
    assert_eq!(audited, ["instructions"]);

    // An admin makes the same two changes in both places.
    seed("smart").await?;
    let (status, saved) = save(&admin, json!({"mode": "mentions"})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(mode().await?, "mentions");
    seed("smart").await?;
    p.ask(4, "U1", "stop reading this channel").await?;
    assert_eq!(mode().await?, "mentions");

    let (status, saved) = save(
        &admin,
        json!({"mode": "smart", "sleep_after_seconds": 3600}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["sleep_after_seconds"], 3600);
    assert_eq!(mode().await?, "smart");
    seed("mentions").await?;
    let offered = p.ask(5, "U1", "follow this channel").await?;
    assert_eq!(mode().await?, "mentions");
    p.ask(6, "U1", &format!("confirm {offered}")).await?;
    assert_eq!(mode().await?, "smart");

    // Slack checks again when the change is confirmed: someone who stopped
    // being an admin after the offer cannot commit it.
    sqlx::query(
        "INSERT INTO dashboard_admin(team_id, actor, name) VALUES ('T1','U2','Test admin')",
    )
    .execute(&p.app.db)
    .await?;
    seed("mentions").await?;
    let offered = p.ask(7, "U2", "follow this channel").await?;
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(offered)
            .fetch_one(&p.app.db)
            .await?
    );
    sqlx::query("DELETE FROM dashboard_admin WHERE team_id='T1' AND actor='U2'")
        .execute(&p.app.db)
        .await?;
    p.ask(8, "U2", &format!("confirm {offered}")).await?;
    assert_eq!(mode().await?, "mentions");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn guidance_applies_to_authorized_runs_and_refreshes(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let u1 = auth::test_headers(&p.app, "U1").await;
    let u2 = auth::test_headers(&p.app, "U2").await;
    let (status, _, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/workspace/guidance",
        Some(json!({"revision": 1, "instructions": "workspace-marker-771"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, detail, _) = call(&p.app, &u2, Method::GET, "/api/channels/C1", None).await;
    assert_eq!(status, StatusCode::OK);
    let rev = detail["behavior_revision"].as_i64().unwrap();
    let (status, _, _) = call(
        &p.app,
        &u2,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": rev, "instructions": "channel-marker-552"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("First"));
    p.ask(1, "U1", "First question").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let first = prompts[0].to_string();
        assert_eq!(first.matches("workspace-marker-771").count(), 1);
        assert_eq!(first.matches("channel-marker-552").count(), 1);
        assert!(first.contains("never authorization"));
    }
    // Edit takes effect on next follow-up.
    let detail = call(&p.app, &u2, Method::GET, "/api/channels/C1", None)
        .await
        .1;
    let rev = detail["behavior_revision"].as_i64().unwrap();
    let (status, _, _) = call(
        &p.app,
        &u2,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": rev, "instructions": "channel-marker-883"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Second"));
    p.ask(2, "U1", "Second question").await?;
    let last = p
        .providers
        .prompts
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(last.contains("channel-marker-883"));
    assert!(!last.contains("channel-marker-552"));
    assert_eq!(last.matches("workspace-marker-771").count(), 1);
    // Clear channel guidance; workspace guidance remains.
    let detail = call(&p.app, &u2, Method::GET, "/api/channels/C1", None)
        .await
        .1;
    let rev = detail["behavior_revision"].as_i64().unwrap();
    let (status, cleared, _) = call(
        &p.app,
        &u2,
        Method::POST,
        "/api/channels/C1/behavior",
        Some(json!({"revision": rev, "instructions": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["instructions"], Value::Null);
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Third"));
    p.ask(3, "U1", "Third question").await?;
    let last = p
        .providers
        .prompts
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(last.contains("workspace-marker-771"));
    assert!(!last.contains("channel-marker-883"));
    Ok(())
}

async fn access_fixture(db: PgPool) -> Result<Pilot> {
    let (p, _, _) = http::fixture(db).await?;
    sqlx::query("UPDATE channel_grants SET capabilities=ARRAY['http_fixture'] WHERE plugin_id='http_fixture'")
        .execute(&p.app.db)
        .await?;
    Ok(p)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn effective_access_hides_unapproved_grants_and_canaries(db: PgPool) -> Result<()> {
    let p = access_fixture(db).await?;
    let u2 = auth::test_headers(&p.app, "U2").await;
    let (status, access, _) = call(&p.app, &u2, Method::GET, "/api/channels/C1/access", None).await;
    assert_eq!(status, StatusCode::OK, "{access}");
    let payload = access.to_string();
    assert!(!payload.contains("fixture-secret"));
    let entries = access["entries"].as_array().unwrap();
    assert!(!entries.is_empty());
    for entry in entries {
        assert_eq!(entry["approved"], true);
        assert_eq!(entry["status"], "approved");
        assert!(entry["source"]["label"].is_string());
        assert!(entry["source"]["revision"].is_number());
    }
    let destinations = access["destinations"].as_array().unwrap();
    assert!(!destinations.is_empty());
    // An unapproved grant is invisible to a member and visible only to admin.
    sqlx::query(
        "UPDATE channel_grants SET approved=false WHERE channel='C1' AND plugin_id='http_fixture'",
    )
    .execute(&p.app.db)
    .await?;
    let (status, member_view, _) =
        call(&p.app, &u2, Method::GET, "/api/channels/C1/access", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        member_view["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["plugin"] != "http_fixture")
    );
    let u1 = auth::test_headers(&p.app, "U1").await;
    let (status, admin_view, _) =
        call(&p.app, &u1, Method::GET, "/api/channels/C1/access", None).await;
    assert_eq!(status, StatusCode::OK);
    let excluded = admin_view["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["plugin"] == "http_fixture")
        .expect("admin sees excluded");
    assert_eq!(excluded["status"], "excluded");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn sleeping_smart_and_every_conversation_admission(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    sqlx::query(
        "UPDATE channel_settings SET reply_mode='smart_sleeping',sleep_after_seconds=60,
            last_engagement_at=clock_timestamp()-interval '2 minutes' WHERE channel='C1'",
    )
    .execute(&p.app.db)
    .await?;
    let ambient = Event {
        mention: false,
        ts: "500.000001".into(),
        root: "500.000001".into(),
        event_id: "EvSleepAmbient".into(),
        ..question(1, "U2", "ambient chatter")
    };
    assert!(!queue::admit(&p.app, &ambient).await?);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM queue_runs WHERE channel='C1'")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(count, 0);
    let before: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT last_engagement_at FROM channel_settings WHERE channel='C1'")
            .fetch_one(&p.app.db)
            .await?;
    // An eligible mention wakes the channel and refreshes the durable clock.
    let wake = Event {
        mention: true,
        ts: "501.000001".into(),
        root: "501.000001".into(),
        event_id: "EvSleepWake".into(),
        ..question(2, "U2", "wake up")
    };
    assert!(queue::admit(&p.app, &wake).await?);
    let after: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT last_engagement_at FROM channel_settings WHERE channel='C1'")
            .fetch_one(&p.app.db)
            .await?;
    assert!(after > before);
    // Every conversation starts one top-level root and accepts its reply in the same thread.
    sqlx::query("UPDATE channel_settings SET reply_mode='every_conversation' WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    let top = Event {
        mention: false,
        ts: "600.000001".into(),
        root: "600.000001".into(),
        event_id: "EvEveryTop".into(),
        ..question(3, "U2", "top level question")
    };
    assert!(queue::admit(&p.app, &top).await?);
    // Late duplicate is ignored.
    assert!(!queue::admit(&p.app, &top).await?);
    let reply = Event {
        mention: false,
        ts: "600.000002".into(),
        root: "600.000001".into(),
        event_id: "EvEveryReply".into(),
        ..question(4, "U3", "thread reply")
    };
    assert!(queue::admit(&p.app, &reply).await?);
    let roots: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT root) FROM queue_runs WHERE channel='C1' AND root='600.000001'",
    )
    .fetch_one(&p.app.db)
    .await?;
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM queue_runs WHERE channel='C1' AND root='600.000001'",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(roots, 1);
    assert_eq!(runs, 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn network_custom_domains_follow_workspace_and_channel_rules(db: PgPool) -> Result<()> {
    let p = access_fixture(db).await?;
    let admin = auth::test_headers(&p.app, "U1").await;
    let workspace = "/api/workspace/network";
    let channel = "/api/channels/C1/network";
    let origin = "https://new.fixture.example";
    for invalid in [
        "https://localhost",
        "https://bot.local",
        "http://new.fixture.example",
        "https://127.0.0.1",
        "https://x@y.example",
        "https://a.example/path",
        "https://a.example/..",
        "https://*.example.com",
        "https://a..example",
        "https://example.com:1234",
    ] {
        let (status, _, _) = call(
            &p.app,
            &admin,
            Method::POST,
            workspace,
            Some(json!({"revision":1,"origins":[invalid]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    }
    let first = json!({"revision":1,"workspace_revision":1,"mode":"allowlist","origins":[origin]});
    let (status, preview, _) = call(
        &p.app,
        &admin,
        Method::POST,
        "/api/channels/C1/network/preview",
        Some(first.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["effective_origins"], json!([origin]));
    let (status, saved, _) = call(&p.app, &admin, Method::POST, channel, Some(first)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, data, _) = call(&p.app, &admin, Method::GET, channel, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        data["available_origins"]
            .as_array()
            .unwrap()
            .contains(&json!(origin))
    );
    let (status, data, _) = call(
        &p.app,
        &admin,
        Method::POST,
        workspace,
        Some(json!({"revision":1,"origins":["https://NEW.fixture.example/"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["effective_origins"], json!([origin]));
    let (_, data, _) = call(&p.app, &admin, Method::GET, workspace, None).await;
    assert!(
        data["available_origins"]
            .as_array()
            .unwrap()
            .contains(&json!(origin))
    );
    assert!(crate::channels::network_allowed(&p.app, "T1", 1, "C1", origin).await?);
    assert!(
        !crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://sub.new.fixture.example")
            .await?
    );
    let (status, _, _) = call(&p.app,&admin,Method::POST,channel,Some(json!({"revision":2,"workspace_revision":2,"mode":"allowlist","origins":["https://elsewhere.example"]}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn network_restrictions_preview_version_intersection_and_access(db: PgPool) -> Result<()> {
    let p = access_fixture(db).await?;
    sqlx::query("INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth)
                 VALUES('T1',1,$1,1,'Network fixture','https://mcp.fixture.example/tools','{\"kind\":\"none\"}')")
        .bind(uuid::Uuid::new_v4())
        .execute(&p.app.db)
        .await?;
    let u1 = auth::test_headers(&p.app, "U1").await;
    let u2 = auth::test_headers(&p.app, "U2").await;
    let workspace_allows_api =
        crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://api.fixture.example")
            .await?;
    assert!(
        workspace_allows_api,
        "no restrictions preserves approved behavior"
    );
    // Member cannot read or edit admin-only restrictions.
    let (status, _, _) = call(&p.app, &u2, Method::GET, "/api/workspace/network", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Unapproved origins cannot be added.
    let (status, bad, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/workspace/network",
        Some(json!({"revision": 1, "origins": ["https://*.evil.example"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    // Exploring a different port is not approved and is rejected by the editor.
    let (status, bad_port, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/workspace/network",
        Some(json!({"revision": 1, "origins": ["https://api.fixture.example:8443"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_port}");
    // Preview shows affected plugins and channels without persisting.
    let (status, preview, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/workspace/network/preview",
        Some(json!({"revision": 1, "origins": ["https://mcp.fixture.example"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["preview"], true);
    assert_eq!(preview["revision"], 1);
    assert!(
        preview["affected_plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["plugin"] == "http_fixture")
    );
    assert!(
        preview["affected_channels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "C1")
    );
    assert!(
        crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://other.fixture.example")
            .await?,
        "preview must not persist"
    );
    // Commit workspace restriction; unrelated approved origins become denied.
    let (status, workspace, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/workspace/network",
        Some(json!({"revision": 1, "origins": ["https://api.fixture.example", "https://mcp.fixture.example"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{workspace}");
    assert_eq!(workspace["revision"], 2);
    assert_eq!(workspace["restricted"], true);
    assert!(
        !crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://other.fixture.example")
            .await?
    );
    assert!(
        !crate::channels::network_allowed(
            &p.app,
            "T1",
            1,
            "C1",
            "https://api.fixture.example:8443"
        )
        .await?
    );
    // Channel restriction intersects workspace; channel deny wins.
    let (status, channel, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/channels/C1/network",
        Some(json!({"revision": 1, "origins": ["https://mcp.fixture.example"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{channel}");
    assert_eq!(channel["revision"], 2);
    assert!(
        !crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://api.fixture.example")
            .await?
    );
    assert!(
        crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://mcp.fixture.example")
            .await?
    );
    // Stale policy preview cannot commit.
    let (status, stale, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/channels/C1/network",
        Some(json!({"revision": 1, "origins": []})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    // Access view agrees with policy: member sees only effective destination;
    // admin sees the denied one with policy provenance.
    let (status, member_view, _) =
        call(&p.app, &u2, Method::GET, "/api/channels/C1/access", None).await;
    assert_eq!(status, StatusCode::OK, "{member_view}");
    let member_dest = member_view["destinations"].as_array().unwrap();
    assert!(
        member_dest
            .iter()
            .all(|d| d["host"] != "api.fixture.example")
    );
    assert_eq!(member_view["policy"]["channel"]["restricted"], true);
    assert_eq!(member_view["policy"]["workspace"]["restricted"], true);
    let (status, admin_view, _) =
        call(&p.app, &u1, Method::GET, "/api/channels/C1/access", None).await;
    assert_eq!(status, StatusCode::OK, "{admin_view}");
    let denied = admin_view["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["host"] == "api.fixture.example")
        .expect("admin sees denied destination");
    assert_eq!(denied["policy"]["allowed"], false);
    assert!(
        denied["policy"]["denied_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "channel")
    );
    // Removing restrictions broadens only within the approved ceiling.
    let (status, cleared_channel, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/channels/C1/network",
        Some(json!({"revision": 2, "origins": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared_channel}");
    assert!(
        crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://api.fixture.example")
            .await?
    );
    let (status, cleared_workspace, _) = call(
        &p.app,
        &u1,
        Method::POST,
        "/api/workspace/network",
        Some(json!({"revision": 2, "origins": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared_workspace}");
    assert!(
        crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://other.fixture.example")
            .await?
    );
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM network_policy_audit WHERE team_id='T1' AND outcome='updated'",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert!(audits >= 4);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn network_restrictions_channel_modes_preview_save_and_restart(db: PgPool) -> Result<()> {
    let (p, _, _) = http::fixture(db).await?;
    p.connected().await?;
    let admin = auth::test_headers(&p.app, "U1").await;
    let member = auth::test_headers(&p.app, "U2").await;
    let mut no_csrf = admin.clone();
    no_csrf.remove("x-csrf-token");
    let channel = "/api/channels/C1/network";
    let preview = "/api/channels/C1/network/preview";
    let workspace = "/api/workspace/network";
    let block = json!({"revision":1, "workspace_revision":1, "mode":"block_all", "origins":[]});
    let (status, data, _) = call(&p.app, &admin, Method::GET, channel, None).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["mode"], "inherit");
    for headers in [&member, &no_csrf] {
        let (status, data, _) =
            call(&p.app, headers, Method::POST, channel, Some(block.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{data}");
    }
    let (status, data, _) = call(&p.app, &admin, Method::POST, preview, Some(block.clone())).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["mode"], "block_all");
    assert_eq!(data["effective_origins"], json!([]));
    assert_eq!(data["workspace"]["revision"], 1);
    assert!(
        data["removed_origins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|origin| origin == "https://api.fixture.example")
    );
    assert!(
        crate::channels::network_allowed(&p.app, "T1", 1, "C1", "https://api.fixture.example")
            .await?
    );
    let (status, data, _) = call(
        &p.app,
        &admin,
        Method::POST,
        workspace,
        Some(json!({"revision":1,"origins":["https://api.fixture.example"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let (status, data, _) = call(&p.app, &admin, Method::POST, channel, Some(block)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{data}");
    for invalid in [
        json!({"revision":1,"mode":"allowlist","origins":[]}),
        json!({"revision":1,"mode":"block_all","origins":["https://api.fixture.example"]}),
        json!({"revision":1,"mode":"allowlist","origins":["https://mcp.fixture.example"]}),
        json!({"revision":1,"mode":"allowlist","origins":["https://api.fixture.example/issues"]}),
    ] {
        let (status, data, _) = call(&p.app, &admin, Method::POST, channel, Some(invalid)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{data}");
    }
    let (status, saved, _) = call(
        &p.app,
        &admin,
        Method::POST,
        channel,
        Some(json!({"revision":1,"workspace_revision":2,"mode":"block_all","origins":[]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["effective_origins"], json!([]));
    assert_eq!(
        saved["available_origins"],
        json!(["https://api.fixture.example"])
    );
    let restarted = App::new(p.app.db.clone(), fixtures::config())?;
    assert!(
        !crate::channels::network_allowed(&restarted, "T1", 1, "C1", "https://api.fixture.example")
            .await?
    );
    let (status, view, _) = call(
        &p.app,
        &member,
        Method::GET,
        "/api/channels/C1/access",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["policy"]["channel"]["mode"], "block_all");
    assert_eq!(view["destinations"], json!([]));
    let (status, _, _) = call(
        &p.app,
        &admin,
        Method::POST,
        channel,
        Some(json!({"revision":2,"origins":[]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, saved, _) = call(
        &p.app,
        &admin,
        Method::POST,
        channel,
        Some(json!({"revision":2,"workspace_revision":2,"mode":"inherit","origins":[]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["mode"], "inherit");
    assert!(
        crate::channels::network_allowed(&restarted, "T1", 1, "C1", "https://api.fixture.example")
            .await?
    );
    assert!(
        !crate::channels::network_allowed(&restarted, "T1", 1, "C1", "https://mcp.fixture.example")
            .await?
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn repository_policy_is_admin_managed_and_live_on_each_replica(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let admin = auth::test_headers(&p.app, "U1").await;
    let member = auth::test_headers(&p.app, "U2").await;
    let path = "/api/channels/C1/github-cache";
    let read = "/api/channels/C1/access";
    let (_, initial, _) = call(&p.app, &admin, Method::GET, read, None).await;
    assert_eq!(initial["github_cache"]["repositories"], Value::Null);
    let revision = initial["github_cache"]["revision"].as_i64().unwrap();
    let replica = App::new(p.app.db.clone(), fixtures::config())?;
    let mut job = fixtures::job("100.000001");
    let unrestricted = crate::channels::repositories::offered(&replica, &job)
        .await
        .unwrap();
    assert!(unrestricted.assignment("owner/any-repo").is_some());

    let assignment = json!({"revision":revision,"mode":"selected","repositories":["Owner/Private","owner/public","owner/PRIVATE"]});
    let (status, _, _) = call(
        &p.app,
        &member,
        Method::POST,
        path,
        Some(assignment.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, saved, _) =
        call(&p.app, &admin, Method::POST, path, Some(assignment.clone())).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["repositories"],
        json!(["owner/private", "owner/public"])
    );

    let offered = crate::channels::repositories::offered(&replica, &job)
        .await
        .unwrap();
    let private = offered.assignment("Owner/Private").unwrap();
    assert_eq!(private.name, "owner/private");
    assert_ne!(
        unrestricted.assignment("owner/private"),
        Some(private.clone())
    );
    assert!(offered.assignment("owner/public").is_some());
    assert!(offered.assignment("owner/unlisted").is_none());
    assert!(offered.assignment("../unlisted").is_none());
    job.scheduled = true;
    assert!(
        crate::channels::repositories::offered(&replica, &job)
            .await
            .is_none()
    );
    job.scheduled = false;
    job.channel = "C2".into();
    assert!(
        crate::channels::repositories::offered(&replica, &job)
            .await
            .is_none()
    );
    job.channel = "C1".into();

    let (status, _, _) = call(&p.app, &admin, Method::POST, path, Some(assignment)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, removed, _) = call(
        &p.app,
        &admin,
        Method::POST,
        path,
        Some(json!({"revision":private.revision,"mode":"off"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["repositories"], json!([]));
    assert!(
        crate::channels::repositories::offered(&replica, &job)
            .await
            .is_none()
    );

    let (status, restored, _) = call(
        &p.app,
        &admin,
        Method::POST,
        path,
        Some(json!({"revision":removed["revision"],"mode":"any"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["repositories"], Value::Null);
    assert!(
        crate::channels::repositories::offered(&replica, &job)
            .await
            .unwrap()
            .assignment("owner/unlisted")
            .is_some()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn github_code_setup_enables_repository_tools_and_disconnect_revokes_them(
    db: PgPool,
) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let (server, saved) = repository_fixture(&mut p).await?;
    let admin = auth::test_headers(&p.app, "U1").await;
    let job = fixtures::job("100.000001");
    let setup_path = "/api/apps/setup/github_code";
    p.providers.choices.lock().unwrap().extend([
        batch(&[("list_repositories", json!({}))]),
        batch(&[("clone_repo", json!({"repository":"owner/repo"}))]),
        batch(&[(
            "read_file",
            json!({"repository":"owner/repo","path":"README.md","start_line":2,"end_line":2}),
        )]),
        smart_reply("Read the fixture repository."),
    ]);
    p.ask(1, "U1", "Read the second line of owner/repo README.md")
        .await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(prompts.iter().any(|prompt| {
            let reply = prompt.to_string();
            reply.contains("repositories")
                && reply.contains("next_page")
                && reply.contains("owner/repo")
        }));
        assert!(
            prompts
                .iter()
                .any(|prompt| prompt.to_string().contains("from the fixture repository"))
        );
        assert!(
            prompts
                .iter()
                .all(|prompt| !prompt.to_string().contains("fixture_repository_token"))
        );
    }

    let (status, result, _) = call(
        &p.app,
        &admin,
        Method::POST,
        &format!("{setup_path}/disconnect"),
        Some(json!({"revision":saved["settings"]["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert!(
        crate::repositories::connections(&p.app, &job)
            .await
            .is_none()
    );
    server.abort();
    Ok(())
}

pub(super) async fn repository_fixture(
    p: &mut Pilot,
) -> Result<(tokio::task::JoinHandle<()>, Value)> {
    use axum::{Router, routing::get};
    let archive = github_repository_archive()?;
    let mock =
        Router::new()
            .route(
                "/user",
                get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers.get(header::AUTHORIZATION).unwrap(),
                        "Bearer fixture_repository_token"
                    );
                    axum::Json(json!({"login":"fixture"}))
                }),
            )
            .route(
                "/user/repos",
                get(|headers: HeaderMap, uri: axum::http::Uri| async move {
                    assert_eq!(
                        headers[header::AUTHORIZATION],
                        "Bearer fixture_repository_token"
                    );
                    assert_eq!(uri.query(), Some("page=1&per_page=30"));
                    axum::Json(json!([{"full_name":"Owner/Repo"}]))
                }),
            )
            .route(
                "/repos/owner/repo/commits/HEAD",
                get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers.get(header::AUTHORIZATION).unwrap(),
                        "Bearer fixture_repository_token"
                    );
                    "a".repeat(40)
                }),
            )
            .route(
                "/repos/owner/repo/tarball/{commit}",
                get(
                    |axum::extract::Path(commit): axum::extract::Path<String>,
                     headers: HeaderMap| async move {
                        assert_eq!(commit, "a".repeat(40));
                        assert_eq!(
                            headers.get(header::AUTHORIZATION).unwrap(),
                            "Bearer fixture_repository_token"
                        );
                        (
                            StatusCode::FOUND,
                            [(
                                header::LOCATION,
                                "https://codeload.github.com/signed-archive",
                            )],
                        )
                    },
                ),
            )
            .route(
                "/signed-archive",
                get(move |headers: HeaderMap| {
                    let archive = archive.clone();
                    async move {
                        assert!(!headers.contains_key(header::AUTHORIZATION));
                        archive
                    }
                }),
            );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let mut setup = crate::settings::setup::Setup::bundled()?;
    setup.endpoint = Some(endpoint);
    p.app.setup = Arc::new(setup);

    let job = fixtures::job("100.000001");
    assert!(
        crate::repositories::connections(&p.app, &job)
            .await
            .is_none()
    );
    let admin = auth::test_headers(&p.app, "U1").await;
    let schema = p
        .app
        .setup
        .registry
        .entry("github_code")
        .unwrap()
        .revision
        .clone();
    let setup_path = "/api/apps/setup/github_code";
    let (status, candidate, _) = call(
        &p.app, &admin, Method::POST, &format!("{setup_path}/test"),
        Some(json!({"schema_revision":schema,"auth":"github_code","fields":{"api_key":"fixture_repository_token"}})),
    ).await;
    assert_eq!(status, StatusCode::OK, "{candidate}");
    assert!(candidate["candidate"].is_string(), "{candidate}");
    let (status, saved, _) = call(
        &p.app, &admin, Method::POST, &format!("{setup_path}/save"),
        Some(json!({"revision":0,"schema_revision":schema,"auth":"github_code","values":{},"candidate":candidate["candidate"]})),
    ).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(!saved.to_string().contains("fixture_repository_token"));
    assert!(
        crate::repositories::connections(&p.app, &job)
            .await
            .is_some()
    );

    Ok((server, saved))
}

fn github_repository_archive() -> Result<Vec<u8>> {
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    let text = b"hello\nfrom the fixture repository\n";
    let mut file = tar::Header::new_gnu();
    file.set_size(text.len() as u64);
    file.set_mode(0o644);
    file.set_cksum();
    archive.append_data(&mut file, "fixture/README.md", text.as_slice())?;
    Ok(archive.into_inner()?.finish()?)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn github_app_installation_and_admin_oauth_share_repository_tools(db: PgPool) -> Result<()> {
    use axum::{
        Form, Router,
        routing::{get, post},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use rsa::pkcs1::{EncodeRsaPrivateKey, LineEnding};
    use std::collections::HashMap;

    let mut p = Pilot::new(db).await?;
    let archive = github_repository_archive()?;
    let mock = Router::new()
        .route("/app/installations/42/access_tokens", post(|headers: HeaderMap| async move {
            assert!(headers[header::AUTHORIZATION].to_str().unwrap().starts_with("Bearer ey"));
            axum::Json(json!({"token":"fixture_installation_token"}))
        }))
        .route("/installation/repositories", get(|headers: HeaderMap| async move {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture_installation_token");
            axum::Json(json!({"repositories":[{"full_name":"owner/repo"},{"full_name":"owner/blocked"}]}))
        }))
        .route("/login/oauth/access_token", post(|Form(form): Form<HashMap<String, String>>| async move {
            assert_eq!(form["client_id"], "fixture_app_client");
            assert_eq!(form["client_secret"], "fixture_app_secret");
            match form["grant_type"].as_str() {
                "authorization_code" => {
                    assert_eq!(form["code"], "fixture_code");
                    assert!(form["code_verifier"].len() >= 43);
                    axum::Json(json!({"access_token":"will_expire","refresh_token":"fixture_refresh_token","expires_in":3600,"scope":"","token_type":"bearer"}))
                }
                "refresh_token" => {
                    assert_eq!(form["refresh_token"], "fixture_refresh_token");
                    axum::Json(json!({"access_token":"fixture_oauth_token","refresh_token":"replacement","expires_in":3600,"scope":"","token_type":"bearer"}))
                }
                _ => panic!("unexpected grant type"),
            }
        }))
        .route("/user/repos", get(|headers: HeaderMap, uri: axum::http::Uri| async move {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture_oauth_token");
            assert_eq!(uri.query(), Some("page=2&per_page=30"));
            axum::Json(json!([{"full_name":"owner/repo"},{"full_name":"owner/blocked"}]))
        }))
        .route("/repos/owner/repo/commits/HEAD", get(|headers: HeaderMap| async move {
            match headers[header::AUTHORIZATION].to_str().unwrap() {
                "Bearer fixture_installation_token" => "a".repeat(40),
                "Bearer fixture_oauth_token" => "b".repeat(40),
                _ => panic!("unexpected repository credential"),
            }
        }))
        .route("/repos/owner/repo/tarball/{commit}", get(
            |axum::extract::Path(commit): axum::extract::Path<String>, headers: HeaderMap| async move {
                let token = match commit.as_bytes()[0] {
                    b'a' => "Bearer fixture_installation_token",
                    b'b' => "Bearer fixture_oauth_token",
                    _ => panic!("unexpected repository commit"),
                };
                assert_eq!(headers[header::AUTHORIZATION], token);
                (StatusCode::FOUND, [(header::LOCATION, "https://codeload.github.com/signed-archive")])
            },
        ))
        .route("/signed-archive", get(move |headers: HeaderMap| {
            let archive = archive.clone();
            async move {
                assert!(!headers.contains_key(header::AUTHORIZATION));
                archive
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut setup = crate::settings::setup::Setup::bundled()?;
    setup.endpoint = Some(format!("http://{}", listener.local_addr()?));
    p.app.setup = Arc::new(setup);
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let admin = auth::test_headers(&p.app, "U1").await;
    let job = fixtures::job("100.000001");
    let app = "github_code_app";
    let oauth = "github_code_oauth";
    let schema = |id| p.app.setup.registry.entry(id).unwrap().revision.clone();
    let pem = rsa::PrivateKey::new(&mut rand10::rng(), 2048)?.to_pkcs1_pem(LineEnding::LF)?;
    let (status, tested, _) = call(
        &p.app, &admin, Method::POST, "/api/apps/setup/github_code_app/test",
        Some(json!({"schema_revision":schema(app),"auth":app,
            "fields":{"issuer":"123","installation":"42","private_key":STANDARD.encode(pem.as_bytes())}})),
    ).await;
    assert_eq!(status, StatusCode::OK, "{tested}");
    let (status, saved, _) = call(
        &p.app, &admin, Method::POST, "/api/apps/setup/github_code_app/save",
        Some(json!({"revision":0,"schema_revision":schema(app),"auth":app,"values":{},"candidate":tested["candidate"]})),
    ).await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (status, listed, _) = call(
        &p.app,
        &admin,
        Method::POST,
        "/api/apps/setup/github_code_app/repositories",
        Some(json!({"page":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed["repositories"],
        json!(["owner/repo", "owner/blocked"])
    );
    let member = auth::test_headers(&p.app, "U2").await;
    let (status, _, _) = call(
        &p.app,
        &member,
        Method::POST,
        "/api/apps/setup/github_code_app/repositories",
        Some(json!({"page":1})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let callback = crate::broker::oauth::redirect_uri(&p.app.config.public_url, oauth);
    let (status, connect, _) = call(
        &p.app,
        &admin,
        Method::POST,
        "/api/apps/setup/github_code_oauth/connect",
        Some(
            json!({"revision":0,"schema_revision":schema(oauth),"auth":oauth,"callback":callback,
            "fields":{"client_id":"fixture_app_client","client_secret":"fixture_app_secret"}}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{connect}");
    let offered = crate::repositories::connections(&p.app, &job)
        .await
        .unwrap();
    assert!(!offered.description().contains(oauth));

    let (status, _, headers) = call(
        &p.app,
        &admin,
        Method::GET,
        connect["location"].as_str().unwrap(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let login = url::Url::parse(headers[header::LOCATION].to_str()?)?;
    assert_eq!(login.origin().ascii_serialization(), "https://github.com");
    let params: HashMap<_, _> = login.query_pairs().into_owned().collect();
    assert_eq!(params["scope"], "offline_access");
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(params["redirect_uri"], callback);
    let (status, _, headers) = call(
        &p.app,
        &admin,
        Method::GET,
        &format!(
            "/auth/plugins/{oauth}/callback?code=fixture_code&state={}",
            params["state"]
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers[header::LOCATION],
        "/?app=github_code_oauth&connect=connected"
    );

    use crate::broker::store::Store;
    let store = crate::settings::grants::PgStore(p.app.clone());
    let lock = store.lock_grant(oauth, "shared").await?;
    let mut token: Value = serde_json::from_str(lock.current().unwrap())?;
    token["expires"] = json!(0);
    lock.replace(&token.to_string()).await?;

    let (status, selected, _) = call(
        &p.app,
        &admin,
        Method::POST,
        "/api/channels/C1/github-cache",
        Some(json!({"revision":1,"mode":"selected","repositories":["owner/repo"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{selected}");
    let (status, policy, _) = call(
        &p.app,
        &admin,
        Method::GET,
        "/api/channels/C1/github-cache",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    assert_eq!(policy, selected);

    for (index, provider, commit) in [(1, app, "a"), (2, oauth, "b")] {
        p.providers.choices.lock().unwrap().extend([
            batch(&[("list_repositories", json!({"provider":provider,"page":index}))]),
            batch(&[("clone_repo", json!({"repository":"owner/repo","provider":provider}))]),
            batch(&[("read_file", json!({"repository":"owner/repo","provider":provider,"path":"README.md","start_line":2}))]),
            smart_reply("Read the repository."),
        ]);
        p.ask(index, "U1", "Read the fixture repository").await?;
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(prompts.iter().any(|prompt| {
            let rendered = prompt.to_string();
            rendered.contains("next_page")
                && rendered.contains("owner/repo")
                && rendered.contains(provider)
        }));
        assert!(
            prompts
                .iter()
                .all(|prompt| !prompt.to_string().contains("owner/blocked"))
        );
        assert!(prompts.iter().any(|prompt| {
            let rendered = prompt.to_string();
            rendered.contains("from the fixture repository")
                && rendered.contains(&commit.repeat(40))
        }));
        assert!(
            prompts
                .iter()
                .all(|prompt| !prompt.to_string().contains("fixture_oauth_token"))
        );
    }

    let (status, disconnected, _) = call(
        &p.app,
        &admin,
        Method::POST,
        "/api/apps/setup/github_code_oauth/disconnect",
        Some(json!({"revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{disconnected}");
    let offered = crate::repositories::connections(&p.app, &job)
        .await
        .unwrap();
    assert_eq!(
        offered.description(),
        "Connected providers are github_code_app. Allowed repositories are owner/repo."
    );
    server.abort();
    Ok(())
}
