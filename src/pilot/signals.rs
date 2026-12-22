use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::{Method, Uri},
    routing::any,
};

/// Path of Datadog's hosted MCP endpoint on the fake.
pub(super) const MONITORS_MCP: &str = "/api/unstable/mcp-server/mcp";

pub(super) async fn serve(app: &mut App, providers: Arc<FakeProviders>) -> Result<()> {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    app.broker_endpoint = Some(format!("http://{}", socket.local_addr()?));
    app.http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let router = Router::new().fallback(any(handle)).with_state(providers);
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    Ok(())
}

async fn handle(
    State(p): State<Arc<FakeProviders>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: axum::body::Bytes,
) -> Result<Json<Value>, StatusCode> {
    if headers
        .get("dd-api-key")
        .is_none_or(|k| k != "fixture-secret-api")
        || headers
            .get("dd-application-key")
            .is_none_or(|k| k != "fixture-secret-app" && k != "app")
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let data = match (method, uri.path()) {
        (Method::GET, "/api/v2/validate_keys") => return Ok(Json(json!({"status":"ok"}))),
        // Monitors and alerts are read through Datadog's hosted MCP endpoint,
        // with the same key pair as the REST reads below.
        (Method::POST, MONITORS_MCP) => {
            let request: Value = serde_json::from_slice(&body).unwrap();
            if request["method"] == "server/discover" {
                return Ok(Json(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                    "resultType":"complete","capabilities":{"tools":{}},"ttlMs":60000,
                    "cacheScope":"public","acceptedVersion":"2026-07-28",
                    "supportedVersions":["2026-07-28","2025-11-25"]}})));
            }
            assert_eq!(request["method"], "tools/call");
            assert_eq!(request["params"]["name"], "search_datadog_monitors");
            let arguments = &request["params"]["arguments"];
            if arguments["query"] == "status:alert" {
                // The default connection summary: record the exact search.
                p.external
                    .lock()
                    .unwrap()
                    .push(format!("{MONITORS_MCP} {arguments}"));
            } else {
                p.calls.lock().unwrap().push(("datadog".into(), false));
            }
            return Ok(Json(json!({"jsonrpc":"2.0","id":request["id"],"result":{
            "content":[{"type":"text","text":include_str!(
                "../../plugins/datadog/fixtures/monitors.json"
            )}]}})));
        }
        (Method::POST, "/api/v2/events/search") => {
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert!(request["filter"]["from"] == "1765360800000");
            assert!(request["filter"]["to"] == "1765361699999");
            assert!(request["filter"]["query"] == "@monitor.id:81 service:checkout env:prod");
            r#"{"data":[{"id":"historical-event","attributes":{"timestamp":"2025-12-10T10:02:00Z","status":"error","service":"checkout","tags":["env:prod"],"attributes":{"monitor_id":81},"message":"omit-body"}},{"id":"unrelated-alert","attributes":{"timestamp":"2025-12-15T10:02:00Z","service":"checkout","tags":["env:prod"],"attributes":{"monitor_id":81}}}]}"#
        }
        (Method::GET, "/api/v1/query") => {
            include_str!("../../plugins/datadog/fixtures/metrics.json")
        }
        (Method::POST, path @ ("/api/v2/logs/events/search" | "/api/v2/spans/events/search")) => {
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["page"]["limit"], 10);
            if path.contains("logs") {
                if p.fail_logs.load(Ordering::Relaxed) {
                    p.calls.lock().unwrap().push(("datadog".into(), false));
                    return Err(StatusCode::FORBIDDEN);
                }
                // A test may plant the next log page.
                if let Some(planted) = p.next_result.lock().unwrap().take() {
                    p.calls.lock().unwrap().push(("datadog".into(), false));
                    return Ok(Json(planted));
                }
                include_str!("../../plugins/datadog/fixtures/logs.json")
            } else {
                include_str!("../../plugins/datadog/fixtures/spans.json")
            }
        }
        _ => return Err(StatusCode::NOT_FOUND),
    };
    p.calls.lock().unwrap().push(("datadog".into(), false));
    Ok(Json(serde_json::from_str(data).unwrap()))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn saved_pair_survives_restart_and_revocation_removes_the_tools(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    p.connected().await?;
    let mut replica = App::new(p.app.db.clone(), fixtures::config())?;
    replica.slack = p.slack.clone();
    replica.providers = p.providers.clone();
    serve(&mut replica, p.providers.clone()).await?;
    p.app = replica;
    p.providers.choices.lock().unwrap().extend([batch(&[
 ("datadog_search_logs",json!({"query":"timeout","minutes":30,"service":"checkout","environment":"prod"})),
 ("datadog_search_traces",json!({"query":"5f2b9c0e1a3d4b6c","minutes":30,"service":"checkout","environment":"prod"})),
 ("datadog_query_metrics",json!({"metric":"system.cpu.user","aggregation":"avg","minutes":30,"service":"checkout","environment":"prod"}))
 ]),smart_reply("Checked the signals.")]);
    p.ask(1, "U1", "Check checkout").await?;
    let messages = p.providers.prompts.lock().unwrap().last().unwrap()["messages"].to_string();
    for value in ["AQAAAYvLog1", "AwAAAYvSpan1", "latest_ms_value"] {
        assert!(messages.contains(value), "{value}");
    }
    // The loaded Datadog guide may say "private"; fixture values are `private-…`.
    for value in ["private-", "fixture-secret", "41111111"] {
        assert!(!messages.contains(value), "{value}");
    }
    sqlx::query(
        "UPDATE channel_grants SET approved=false WHERE plugin_id='datadog' AND channel='C1'",
    )
    .execute(&p.app.db)
    .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Checked again."));
    p.ask(2, "U1", "Check again").await?;
    assert!(
        !p.providers.prompts.lock().unwrap().last().unwrap()["tools"]
            .to_string()
            .contains("datadog_")
    );
    assert_eq!(p.providers.calls.lock().unwrap().len(), 3);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn reviewed_embedded_upgrade_preserves_installation_state(db: PgPool) -> Result<()> {
    let app = App::new(db.clone(), fixtures::config())?;
    let team = &app.config.team_id;
    sqlx::query("INSERT INTO workspace(team_id,generation) VALUES ($1,$2)")
        .bind(team)
        .bind(app.config.generation)
        .execute(&db)
        .await?;
    let previous = include_bytes!("../../plugins/datadog/fixtures/embedded-2dbed5c.json");
    sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
        VALUES ($1,'datadog',encode(sha256($2),'hex'),$2,'embedded',encode(sha256($2),'hex'),'embedded',true,'null')")
        .bind(team).bind(previous.as_slice()).execute(&db).await?;
    sqlx::query("INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'disabled' FROM plugin_versions")
        .execute(&db).await?;
    initialize(&app).await?;
    initialize(&app).await?;
    let installed: (i64, i64, String) = sqlx::query_as(
        "SELECT revision,epoch,state FROM plugin_installations WHERE plugin_id='datadog'",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(installed, (2, 2, "disabled".into()));
    assert_eq!(
        crate::registry::apply(
            &app,
            &json!({"plugin":"datadog","action":"enable","expected":2,"actor":"admin"}).to_string()
        )
        .await?,
        3
    );
    assert!(
        crate::registry::load(&app, None)
            .await?
            .tools
            .registry
            .get("datadog")
            .is_ok()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn historical_monitor_read_keeps_only_the_requested_incident(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "datadog_search_events",
            json!({
              "start":"2025-12-10T05:00:00-05:00","end":"2025-12-10T10:15:00Z",
              "monitor_id":"81","service":"checkout","environment":"prod"
            }),
        )]),
        smart_reply("Found a monitor event."),
    ]);
    p.ask(1, "U1", "Investigate the earlier checkout alert")
        .await?;
    let messages = p.providers.prompts.lock().unwrap().last().unwrap()["messages"].to_string();
    assert!(messages.contains("historical-event") && messages.contains("partial"));
    assert!(!messages.contains("unrelated-alert") && !messages.contains("omit-body"));
    assert_eq!(p.providers.calls.lock().unwrap().len(), 1);
    Ok(())
}
