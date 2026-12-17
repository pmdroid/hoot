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
async fn channel_behavior_http_roundtrip_and_locks(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let u1 = auth::test_headers(&p.app, "U1").await;
    let u2 = auth::test_headers(&p.app, "U2").await;
    let (status, list, _) = call(&p.app, &u1, Method::GET, "/api/channels", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["channels"][0]["id"], "C1");
    assert_eq!(list["channels"][0]["locks"]["mode"], false);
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
    let tool = batch(&[(
        "slack_set_response_mode",
        json!({"mode": "threads", "instructions": "Use calm concise updates"}),
    )]);
    p.providers.choices.lock().unwrap().extend([
        tool,
        json!({"finish_reason":"stop","message":{"role":"assistant","content":"Draft only"}}),
    ]);
    let id = p
        .ask(1, "U2", "Please use calm concise updates in this channel")
        .await?;
    // Another member cannot redeem the requester's preview.
    p.ask(2, "U3", &format!("confirm {id}")).await?;
    let detail = call(
        &p.app,
        &auth::test_headers(&p.app, "U1").await,
        Method::GET,
        "/api/channels/C1",
        None,
    )
    .await
    .1;
    assert_eq!(detail["instructions"], Value::Null);
    // Same member confirms; details show committed guidance.
    p.ask(3, "U2", &format!("confirm {id}")).await?;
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
    let proposal: String = sqlx::query_scalar("SELECT coalesce(proposal::text,'') FROM queue_runs WHERE channel='C1' ORDER BY received_at DESC LIMIT 5")
        .fetch_one(&p.app.db).await.unwrap_or_default();
    assert!(!proposal.contains("calm concise"));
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

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn effective_access_separates_links_and_hides_canaries(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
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
    let links = access["links"].as_array().unwrap();
    let destination_hosts: std::collections::BTreeSet<_> = destinations
        .iter()
        .filter_map(|d| d["host"].as_str())
        .collect();
    for link in links {
        assert_eq!(link["purpose"], "link");
        assert!(
            !destination_hosts.contains(link["host"].as_str().unwrap()),
            "declared link appeared as destination: {link}"
        );
    }
    // An unapproved grant is invisible to a member and visible only to admin.
    sqlx::query(
        "UPDATE channel_grants SET approved=false WHERE channel='C1' AND plugin_id='linear'",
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
            .all(|e| e["plugin"] != "linear")
    );
    let u1 = auth::test_headers(&p.app, "U1").await;
    let (status, admin_view, _) =
        call(&p.app, &u1, Method::GET, "/api/channels/C1/access", None).await;
    assert_eq!(status, StatusCode::OK);
    let excluded = admin_view["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["plugin"] == "linear")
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
