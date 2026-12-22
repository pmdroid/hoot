use super::*;
use crate::broker::{
    store::Store,
    tests::{FIXTURE_APPROVAL, registry},
};
use crate::settings::grants::{PgStore, fixture_fields};
use axum::{Router, http::Uri, response::IntoResponse, routing::any};
use std::sync::Mutex;

const PLUGIN: &str = "http_fixture";
const SOURCE: &str = "https://api.fixture.example/v1/projects/p1/items";
pub(super) type Requests = Arc<Mutex<Vec<String>>>;

/// How many confirmed creates reached the fixture service.
pub(super) fn writes(log: &Requests) -> usize {
    log.lock()
        .unwrap()
        .iter()
        .filter(|uri| *uri == "/v1/projects/p1/items")
        .count()
}

fn catalog() -> Result<Arc<agent::Catalog>> {
    let mut manifest: Value = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/tool-fixtures.json"
    )))?;
    manifest["providers"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] == PLUGIN);
    let tools =
        agent::Catalog::with_registry(&manifest.to_string(), Arc::new(registry(FIXTURE_APPROVAL)))?;
    Ok(Arc::new(tools))
}

pub(super) async fn fixture(db: PgPool) -> Result<(Pilot, App, Requests)> {
    let p = Pilot::new(db.clone()).await?;
    fixture_from(p, db).await
}

/// The SDK HTTP fixture plugin, installed and granted for reads (`items`)
/// and writes (`create`) on project `p1` in C1, with its fake service.
pub(super) async fn fixture_from(mut p: Pilot, db: PgPool) -> Result<(Pilot, App, Requests)> {
    let log = Requests::default();
    let seen = log.clone();
    let replica = db.clone();
    let fake = p.providers.clone();
    let router = Router::new().fallback(any(move |headers: HeaderMap, uri: Uri, body: String| {
        let db = replica.clone();
        let seen = seen.clone();
        let fake = fake.clone();
        async move {
            assert_eq!(headers["authorization"], "Bearer token-canary");
            seen.lock().unwrap().push(uri.to_string());
            match uri.to_string().as_str() {
                "/v1/projects/p1/items?limit=5&state=open" => {
                    if let Some(response) = fake.next_result.lock().unwrap().take() {
                        return axum::Json(response).into_response();
                    }
                    // A test may hold the list until it releases the shared gate.
                    let gate = fake.issue_detail_gate.lock().unwrap().clone();
                    if let Some(gate) = gate {
                        gate.notified().await;
                    }
                    axum::Json(
                        json!({"items":[{"id":"a0","private":"hidden-canary"}],"next":"closed"}),
                    )
                    .into_response()
                }
                "/v1/projects/p1/items?limit=5&state=closed" => {
                    axum::Json(json!({"items":[{"id":"a1"}]})).into_response()
                }
                "/v1/projects/p1/teams" => axum::Json(json!({
                    "clarification":"Which Queue team should handle this?",
                    "choices":[{"label":"Desktop","value":"p2"}, {"label":"Platform","value":"p1"}]
                }))
                .into_response(),
                "/v1/projects/p1/detail?id=a1" => axum::Json(
                    fake.next_result
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap_or_else(|| json!({"title":"First item"})),
                )
                .into_response(),

                request if request.starts_with("/v1/projects/p1/detail?id=budget-") => {
                    axum::Json(json!({"title":"Timeout"})).into_response()
                }
                "/v1/projects/p1/detail?id=slow" => {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    "late".into_response()
                }
                "/v1/projects/p1/detail?id=large" => "x".repeat(1025).into_response(),
                "/v1/projects/p1/detail?id=bad" => "invalid-canary".into_response(),
                "/v1/projects/p1/detail?id=revoke" | "/v1/projects/p1/detail?id=page" => {
                    sqlx::query("UPDATE channel_grants SET approved=false WHERE plugin_id=$1")
                        .bind(PLUGIN)
                        .execute(&db)
                        .await
                        .unwrap();
                    if uri.query() == Some("id=page") {
                        return axum::Json(json!({"next":"a1"})).into_response();
                    }
                    StatusCode::SERVICE_UNAVAILABLE.into_response()
                }
                "/v1/projects/p1/items" => {
                    if body.contains("rejected") {
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                    if body.contains("ambiguous") {
                        "invalid-canary".into_response()
                    } else {
                        // Only the confirmed title is ever sent.
                        let sent: Value = serde_json::from_str(&body).unwrap();
                        assert!(sent.as_object().is_some_and(|o| o.len() == 1));
                        if body.contains("canary") {
                            assert_eq!(body, r#"{"title":"draft-canary"}"#);
                        }
                        assert!(sent["title"].is_string());
                        axum::Json(json!({"id":"created"})).into_response()
                    }
                }
                _ => StatusCode::FORBIDDEN.into_response(),
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    p.app.tools = catalog()?;
    p.app.broker_endpoint = Some(endpoint.clone());
    let mut other = App::new(db.clone(), fixtures::config())?;
    other.tools = catalog()?;
    other.broker_endpoint = Some(endpoint);
    other.slack = p.slack.clone();
    other.providers = p.providers.clone();
    p.app.http = crate::broker::tests::client();
    other.http = crate::broker::tests::client();
    // This pilot injects its own catalog. Register the matching test planner
    // so admission, retries and confirmations use real installation pins.
    sqlx::query("WITH fixture AS (
        INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
        VALUES ('T1',$1,encode(sha256($2),'hex'),$2,'fixture','1','embedded',true,$3)
        RETURNING team_id,plugin_id,digest)
        INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'enabled' FROM fixture")
        .bind(PLUGIN).bind(crate::registry::fixture_payload(PLUGIN).unwrap())
        .bind(serde_json::from_str::<Value>(FIXTURE_APPROVAL)?).execute(&db).await?;
    fixture_fields(&other, PLUGIN, 1).await?;
    PgStore(other.clone())
        .save_grant(
            PLUGIN,
            "shared",
            &json!({"access":"token-canary","refresh":null,"expires":4102444800_i64,"writes":true})
                .to_string(),
        )
        .await?;
    sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,capabilities,connection_revision,approved)
        SELECT team_id,generation,channel,scope_revision,$1,'shared',op,'{\"project\":\"p1\"}',ARRAY[cap],1,true FROM channel_settings
        CROSS JOIN (VALUES ('read','items'),('write','create')) g(op,cap) WHERE channel='C1'")
        .bind(PLUGIN).execute(&db).await?;
    Ok((p, other, log))
}

pub(super) fn choose(p: &Pilot, name: &str, args: Value) {
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(batch(&[(name, args)]));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn chained_rig_reads_and_source_link(db: PgPool) -> Result<()> {
    let (p, _, log) = fixture(db).await?;
    choose(&p, "http_fixture_items", json!({"project":"p1"}));
    choose(&p, "http_fixture_detail", json!({"project":"p1","id":"a1"}));
    let id = &crate::broker::state_digest(SOURCE)[..16];
    p.providers.choices.lock().unwrap().push_back(json!({"finish_reason":"stop","message":{"role":"assistant","content":format!("First item [[ref:{id}]]")}}));
    p.ask(1, "U1", "List and inspect the first item with a link")
        .await?;
    assert_eq!(log.lock().unwrap().len(), 3);
    let prompts = p.providers.prompts.lock().unwrap();
    assert!(prompts[1]["messages"].to_string().contains("a0"));
    assert!(prompts[1]["messages"].to_string().contains("a1"));
    assert!(prompts[2]["messages"].to_string().contains("First item"));
    assert!(!format!("{prompts:?}").contains("canary"));
    assert_eq!(
        p.slack.sent.lock().unwrap()[0].3,
        format!("First item <{SOURCE}>")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn requester_only_single_use_and_uncertain_write(db: PgPool) -> Result<()> {
    let (mut p, mut other, log) = fixture(db).await?;
    let (capture, _guard) = telemetry::capture::Capture::start();
    for (n, title, status) in [
        (1, "draft-canary", "succeeded"),
        (5, "ambiguous", "uncertain"),
        (9, "rejected", "failed"),
    ] {
        choose(
            &p,
            "http_fixture_create",
            json!({"project":"p1","title":title}),
        );
        let id = p.ask(n, "U1", "Create an item").await?;
        assert!(
            p.slack
                .sent
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .3
                .contains(title)
        );
        let confirm = format!("confirm {id}");
        std::mem::swap(&mut p.app, &mut other);
        p.ask(n + 1, "U2", &confirm).await?;
        let before = log.lock().unwrap().len();
        assert_eq!(before, (n as usize - 1) / 4);
        p.ask(n + 2, "U1", &confirm).await?;
        let result = p.slack.updates.lock().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!result.contains("invalid-canary"));
        assert!(
            result.contains(match status {
                "uncertain" => "outcome could not be verified",
                "failed" => "Could not apply",
                _ => "Change applied",
            }),
            "{result}"
        );
        assert_eq!(p.slack.sent.lock().unwrap().len(), before + 1);
        std::mem::swap(&mut p.app, &mut other);
        p.ask(n + 3, "U1", &confirm).await?;
        assert_eq!(log.lock().unwrap().len(), before + 1);
        let actual: String =
            sqlx::query_scalar("SELECT status FROM plugin_write_receipts WHERE receipt_id=$1")
                .bind(id.to_string())
                .fetch_one(&p.app.db)
                .await?;
        assert_eq!(actual, status);
    }
    assert_eq!(capture.named("plugin.write").len(), 3);
    capture.assert_safe(&[
        "draft-canary",
        "token-canary",
        "invalid-canary",
        "client-canary",
        "fixture.example",
    ]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn failures_are_bounded_and_redacted(db: PgPool) -> Result<()> {
    let (p, _, log) = fixture(db).await?;
    let (capture, _guard) = telemetry::capture::Capture::start();
    for (i, id) in ["denied", "large", "bad", "slow"].into_iter().enumerate() {
        choose(&p, "http_fixture_detail", json!({"project":"p1","id":id}));
        p.ask(i as u32 + 1, "U1", "Read the item").await?;
        assert_eq!(log.lock().unwrap().len(), i + 1);
        let prompts = p.providers.prompts.lock().unwrap();
        let last = prompts.last().unwrap()["messages"].to_string();
        assert!(last.contains("unavailable"));
        assert!(!last.contains("canary"));
    }
    assert!(!capture.events().is_empty());
    capture.assert_safe(&[
        "token-canary",
        "invalid-canary",
        "client-canary",
        "/v1/projects",
        "fixture.example",
    ]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn revoked_while_waiting_for_retry_or_delivery(db: PgPool) -> Result<()> {
    let (p, other, log) = fixture(db.clone()).await?;
    for (i, mode) in [
        "delivery",
        "rotate",
        "actor",
        "scope",
        "capability",
        "retry",
        "page",
    ]
    .into_iter()
    .enumerate()
    {
        log.lock().unwrap().clear();
        p.slack.external.store(false, Ordering::Relaxed);
        fixture_fields(&other, PLUGIN, 1).await?;
        sqlx::query("UPDATE channel_grants SET approved=true,resource='{\"project\":\"p1\"}',capabilities=CASE operation WHEN 'read' THEN '{items}'::text[] ELSE '{create}'::text[] END WHERE plugin_id=$1").bind(PLUGIN).execute(&db).await?;
        let id = match mode {
            "retry" => "revoke",
            "page" => "page",
            _ => "a1",
        };
        choose(&p, "http_fixture_detail", json!({"project":"p1","id":id}));
        let mut event = question(i as u32 + 1, "U1", "Inspect");
        event.mention = true;
        assert!(queue::admit(&p.app, &event).await?);
        p.step(Stage::Read).await?;
        assert_eq!(log.lock().unwrap().len(), 1);
        if !matches!(mode, "retry" | "page") {
            match mode {
                "rotate" => fixture_fields(&other, PLUGIN, 2).await?,
                "actor" => p.slack.external.store(true, Ordering::Relaxed),
                _ => {
                    let change = match mode {
                        "scope" => "resource='{\"project\":\"p2\"}'",
                        "capability" => "capabilities='{}'",
                        _ => "approved=false",
                    };
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "UPDATE channel_grants SET {change} WHERE plugin_id=$1"
                    )))
                    .bind(PLUGIN)
                    .execute(&other.db)
                    .await?;
                }
            }
            worker::process(&other, &p.take(Stage::Send).await?).await?;
        }
        assert!(p.slack.sent.lock().unwrap().is_empty(), "{mode}");
        assert!(queue::claim(&other).await?.is_none());
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn denied_channel_and_target_substitution_never_reach_http(db: PgPool) -> Result<()> {
    let (p, other, log) = fixture(db).await?;
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
        SELECT team_id,generation,'C3','other',true,scope_revision+1,'mentions' FROM workspace")
        .execute(&other.db).await?;
    let mut event = question(1, "U1", "Inspect");
    event.channel = "C3".into();
    choose(&p, "http_fixture_items", json!({"project":"p1"}));
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    assert!(
        !p.providers.prompts.lock().unwrap()[0]["tools"]
            .to_string()
            .contains(PLUGIN)
    );
    if let Some(job) = queue::claim(&p.app).await? {
        worker::process(&p.app, &job).await?;
    }
    choose(&p, "http_fixture_items", json!({"project":"p2"}));
    let mut event = question(2, "U1", "Inspect");
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    assert!(log.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn broker_upgrade_preserves_existing_grants(db: PgPool) -> Result<()> {
    use sqlx::migrate::Migrator;
    let versions: Vec<_> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(versions.windows(2).all(|pair| pair[0] < pair[1]));
    let old = Migrator {
        migrations: MIGRATIONS
            .iter()
            .take_while(|m| m.version < 21)
            .cloned()
            .collect::<Vec<_>>()
            .into(),
        ..Migrator::DEFAULT
    };
    old.run(&db).await?;
    sqlx::raw_sql("INSERT INTO workspace(team_id,generation,active,channel,scope_revision,project_id)
          VALUES ('T1',1,true,'C1',1,'42');
        INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
          VALUES ('T1',1,'C1','one',true,1,'mentions')").execute(&db).await?;
    let grants = "SELECT grants FROM channel_workspace WHERE channel='C1'";
    let before: Value = sqlx::query_scalar(grants).fetch_one(&db).await?;
    assert!(!before.as_array().unwrap().is_empty());
    MIGRATIONS.run(&db).await?;
    assert_eq!(
        sqlx::query_scalar::<_, Value>(grants)
            .fetch_one(&db)
            .await?,
        before
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_write_receipts")
            .fetch_one(&db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn changed_write_or_reconnected_account_requires_fresh_approval(db: PgPool) -> Result<()> {
    let (p, other, log) = fixture(db).await?;
    for n in [1, 3] {
        choose(
            &p,
            "http_fixture_create",
            json!({"project":"p1","title":"draft-canary"}),
        );
        let id = p.ask(n, "U1", "Create an item").await?;
        if n == 1 {
            sqlx::query("UPDATE queue_runs SET proposal=jsonb_set(proposal,'{target,digest}','\"different\"') WHERE id=$1")
                .bind(id).execute(&other.db).await?;
        } else {
            PgStore(other.clone()).save_grant(PLUGIN,"shared",&json!({"access":"replacement","refresh":null,"expires":4102444800_i64,"writes":true}).to_string()).await?;
            let changed = sqlx::query("UPDATE channel_grants SET approved=true WHERE plugin_id=$1 AND NOT approved AND connection_revision>1")
                .bind(PLUGIN).execute(&other.db).await?;
            assert_eq!(changed.rows_affected(), 2);
        }
        p.ask(n + 1, "U1", &format!("confirm {id}")).await?;
        // A proposal edited after its card was posted no longer matches the
        // card. A reconnected account changes the fresh preview instead.
        let expected = if n == 1 {
            "no longer matches the action you approved"
        } else {
            "proposal changed"
        };
        assert!(
            p.slack.updates.lock().unwrap().last().unwrap()["text"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
        assert!(log.lock().unwrap().is_empty());
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn network_restrictions_gate_broker_transport_and_channel_deny_wins(
    db: PgPool,
) -> Result<()> {
    let (p, _, log) = fixture(db).await?;
    // A workspace restriction that excludes the plugin origin stops the request
    // before any outbound transport.
    sqlx::query(
        "INSERT INTO workspace_network_rules(team_id,generation,origin)\n         VALUES('T1',1,'https://blocked.example')",
    )
    .execute(&p.app.db)
    .await?;
    choose(&p, "http_fixture_items", json!({"project":"p1"}));
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("No access."));
    p.ask(1, "U1", "List items").await?;
    assert!(
        log.lock().unwrap().is_empty(),
        "denied origin made a request"
    );
    // Allow the exact approved origin and confirm the request proceeds.
    sqlx::query("DELETE FROM workspace_network_rules WHERE team_id='T1'")
        .execute(&p.app.db)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_network_rules(team_id,generation,origin)\n         VALUES('T1',1,'https://api.fixture.example')",
    )
    .execute(&p.app.db)
    .await?;
    choose(&p, "http_fixture_items", json!({"project":"p1"}));
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Listed."));
    p.ask(2, "U1", "List items again").await?;
    let before_deny = log.lock().unwrap().len();
    assert!(before_deny >= 1);
    // A different port is denied by the channel restriction and deny wins over
    // the workspace allowance.
    sqlx::query(
        "INSERT INTO channel_network_rules(team_id,generation,channel,origin)\n         VALUES('T1',1,'C1','https://api.fixture.example:8443')",
    )
    .execute(&p.app.db)
    .await?;
    choose(&p, "http_fixture_items", json!({"project":"p1"}));
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Blocked."));
    p.ask(3, "U1", "List items blocked").await?;
    assert_eq!(
        log.lock().unwrap().len(),
        before_deny,
        "channel deny must win"
    );
    sqlx::query("DELETE FROM channel_network_rules WHERE team_id='T1' AND channel='C1'")
        .execute(&p.app.db)
        .await?;
    let mut event = question(4, "U1", "Confirm outgoing requests are blocked.");
    event.ts = "300.000004".into();
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let pending = p.take(Stage::Read).await?;
    let policy = p
        .post(
            "/api/channels/C1/network",
            json!({"revision":1,"mode":"block_all","origins":[]}),
        )
        .await?;
    assert_eq!(policy["mode"], "block_all");
    choose(&p, "http_fixture_items", json!({"project":"p1"}));
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Blocked."));
    worker::process(&p.app, &pending).await?;
    p.step(Stage::Send).await?;
    assert_eq!(
        log.lock().unwrap().len(),
        before_deny,
        "block all must not fall back to inheriting because there are no allowlist rows"
    );
    let denied: i64 =
        sqlx::query_scalar("SELECT count(*) FROM network_policy_audit WHERE outcome='denied'")
            .fetch_one(&p.app.db)
            .await?;
    assert!(denied >= 3);
    Ok(())
}

async fn assert_dm_choice_waiting(db: &PgPool, id: uuid::Uuid) -> Result<()> {
    let waiting: bool = sqlx::query_scalar(
        "SELECT stage='read' AND token IS NULL AND ready_at>now()
            AND mcp_ticket IS NOT NULL AND mcp_choice IS NULL AND mcp_selected IS NULL
            AND mcp_delivery_channel='DU1' AND mcp_message_ts='123.000999'
         FROM queue_runs WHERE id=$1",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    assert!(
        waiting,
        "the original ready time, requester and DM receipt must remain pinned"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn requester_choice_continues_same_run_but_does_not_approve_the_write(
    db: PgPool,
) -> Result<()> {
    let (p, _, log) = fixture(db.clone()).await?;
    p.slack.supports_choices.store(true, Ordering::Relaxed);
    p.slack.durable_approvals.store(true, Ordering::Relaxed);
    choose(&p, "http_fixture_choose_team", json!({"project":"p1"}));
    let mut event = question(1, "U1", "Create a Queue item for a team");
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let first = p.take(Stage::Read).await?;
    worker::process(&p.app, &first).await?;
    assert_dm_choice_waiting(&db, first.id).await?;
    let (channel, actor, root, blocks) = p.slack.choice_cards.lock().unwrap()[0].clone();
    assert_eq!(
        (&channel, &actor, &root),
        (&format!("D{}", first.actor), &first.actor, &first.root)
    );
    assert_eq!(blocks[1]["elements"][0]["options"][1]["value"], "1");
    assert!(!blocks.to_string().contains("\"p1\""));
    assert!(p.slack.sent.lock().unwrap().is_empty());
    let mut click = json!({
        "type":"block_actions","team":{"id":"T1"},"api_app_id":"A1","user":{"id":"U2"},
        "container":{"type":"message","is_ephemeral":false,"channel_id":"DU1","message_ts":"123.000999"},
        "actions":[{"type":"static_select","action_id":"hoot_choose","block_id":blocks[1]["block_id"],"selected_option":{"value":"1"}}]
    });
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"choice","payload":click}),
    )
    .await?;
    assert_dm_choice_waiting(&db, first.id).await?;
    click["user"]["id"] = json!("U1");
    click["container"]["channel_id"] = json!("C1");
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"channel-click","payload":click}),
    )
    .await?;
    assert_dm_choice_waiting(&db, first.id).await?;
    assert_eq!(
        sqlx::query_as::<_, (String, String)>("SELECT mcp_delivery_channel,mcp_message_ts FROM queue_runs WHERE id=$1 AND token IS NULL")
            .bind(first.id).fetch_one(&db).await?,
        ("DU1".into(),"123.000999".into())
    );
    // There is no dependency on an open Slack window or in-memory card state.
    p.slack.choice_cards.lock().unwrap().clear();
    click["container"]["channel_id"] = json!("DU1");
    click["container"]["message_ts"] = json!("123.000998");
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"choice","payload":click}),
    )
    .await?;
    assert_dm_choice_waiting(&db, first.id).await?;
    click["container"]["message_ts"] = json!("123.000999");
    click["actions"][0]["selected_option"]["value"] = json!("p1");
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"choice","payload":click}),
    )
    .await?;
    assert_dm_choice_waiting(&db, first.id).await?;
    click["actions"][0]["selected_option"]["value"] = json!("1");
    sqlx::query(
        "UPDATE queue_runs SET mcp_until=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(first.id)
    .execute(&db)
    .await?;
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"expired-choice","payload":click}),
    )
    .await?;
    assert!(
        sqlx::query_scalar::<_, Option<i16>>("SELECT mcp_selected FROM queue_runs WHERE id=$1")
            .bind(first.id)
            .fetch_one(&db)
            .await?
            .is_none()
    );
    sqlx::query(
        "UPDATE queue_runs SET mcp_until=clock_timestamp()+interval '5 minutes' WHERE id=$1",
    )
    .bind(first.id)
    .execute(&db)
    .await?;
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"choice","payload":click}),
    )
    .await?;
    click["actions"][0]["selected_option"]["value"] = json!("0");
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"choice","payload":click}),
    )
    .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i16>("SELECT mcp_selected FROM queue_runs WHERE id=$1")
            .bind(first.id)
            .fetch_one(&db)
            .await?,
        1
    );
    choose(
        &p,
        "http_fixture_create",
        json!({"project":"p1","title":"draft-canary"}),
    );
    let resumed = p.take(Stage::Read).await?;
    assert_eq!(resumed.id, first.id);
    worker::process(&p.app, &resumed).await?;
    assert!(p.providers.prompts.lock().unwrap().iter().any(|prompt| {
        prompt
            .to_string()
            .contains("Verified choice made by the requester")
            && prompt["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("\"value\":\"p1\""))
                })
    }));
    assert_eq!(*log.lock().unwrap(), ["/v1/projects/p1/teams"]);
    // A fresh confirmation, not the option click, authorizes the write.
    p.step(Stage::Send).await?;
    p.confirm_private_proposal(first.id, "U1", "DU1").await?;
    assert_eq!(
        *log.lock().unwrap(),
        ["/v1/projects/p1/teams", "/v1/projects/p1/items"]
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn plugin_choice_fallback_stays_private(db: PgPool) -> Result<()> {
    let (p, _, log) = fixture(db.clone()).await?;
    choose(&p, "http_fixture_choose_team", json!({"project":"p1"}));
    assert!(queue::admit(&p.app, &question(1, "U1", "Create a Queue item for a team")).await?);
    let read = p.take(Stage::Read).await?;
    worker::process(&p.app, &read).await?;
    let canceled: bool = sqlx::query_scalar(
        "SELECT stage='cancelled' AND mcp_ticket IS NULL AND mcp_selected IS NULL
         FROM queue_runs WHERE id=$1",
    )
    .bind(read.id)
    .fetch_one(&db)
    .await?;
    assert!(
        canceled,
        "fallback must end this run without leaving a resumable choice"
    );
    assert!(p.slack.sent.lock().unwrap().is_empty());
    let notes = p.slack.ephemerals.lock().unwrap();
    assert!(notes.iter().any(|(c, u, text)| c == "C1"
        && u == "U1"
        && text.contains("Desktop")
        && text.contains("Platform")
        && !text.contains("p1")));
    assert_eq!(*log.lock().unwrap(), ["/v1/projects/p1/teams"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_failed_read_preserves_the_earlier_finding_and_relevant_gap(db: PgPool) -> Result<()> {
    let (p, _, log) = fixture(db).await?;
    let narrative = "Item a0 is open. I couldn't verify its details.";
    p.providers.choices.lock().unwrap().extend([
        batch(&[("http_fixture_items", json!({"project":"p1"}))]),
        batch(&[("http_fixture_detail", json!({"project":"p1","id":"denied"}))]),
        smart_reply(narrative),
    ]);
    failures::check(&p, 1, "Why is the item open?", "provider_failed", narrative).await?;
    assert_eq!(log.lock().unwrap().len(), 3);
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    let final_input = prompts[2]["messages"].to_string();
    assert!(final_input.contains("a0") && final_input.contains("unavailable"));
    assert!(!final_input.contains("canary"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_failed_read_is_a_gap_even_when_synthesis_fails(db: PgPool) -> Result<()> {
    let (p, _, log) = fixture(db).await?;
    let cut =
        json!({"finish_reason":"length","message":{"role":"assistant","content":"PLANTED-CUT"}});
    p.providers.choices.lock().unwrap().extend([
        batch(&[("http_fixture_items", json!({"project":"p1"}))]),
        batch(&[(
            "http_fixture_detail",
            json!({"project":"p1","id":"PLANTED-denied"}),
        )]),
        cut.clone(),
        cut.clone(),
        cut,
    ]);
    failures::check(
        &p,
        1,
        "Investigate the open item",
        "provider_failed",
        "http_fixture_items (2 returned)",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert!((4..=5).contains(&prompts.len()), "{}", prompts.len());
    let final_prompt = prompts.last().unwrap();
    assert!(final_prompt.get("tools").is_none());
    let wire = final_prompt["messages"].to_string();
    assert!(wire.contains("a0") && wire.contains("http_fixture_detail"));
    assert!(!wire.contains("PLANTED") && !wire.contains("operation_failed"));
    assert_eq!(log.lock().unwrap().len(), 3);
    let posts = p.slack.sent.lock().unwrap();
    assert!(
        posts[0]
            .3
            .contains("couldn't verify results from http_fixture_detail")
    );
    assert!(!posts[0].3.contains("http_fixture_detail ("));
    Ok(())
}
