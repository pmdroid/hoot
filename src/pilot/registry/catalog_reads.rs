//! An installed portable API-key plugin, live admin API, PostgreSQL run pin,
//! and a loopback MCP server. No real credentials or services.
use super::*;
use crate::broker::mcp::{
    catalog_channel::{self, LiveRun},
    catalog_runtime::ChannelAccess,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::atomic::{AtomicUsize, Ordering};

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn catalog_read_runs_only_for_the_same_live_opted_in_turn(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db.clone()).await?;
    let mut archive: Value = serde_json::from_slice(FIRST)?;
    for operation in archive["manifest.json"]["access"]["plugins"][0]["operations"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        operation["body"] = json!(true);
        operation["method"] = json!("POST");
        operation["route"] = json!("/mcp");
        operation["mcp"] = json!("2026-07-28");
    }
    let bytes = serde_json::to_vec(&archive)?;
    let staged = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(&bytes)}),
        )
        .await?;
    p.post(
        "/api/apps/installs",
        json!({"action":"approve","id":staged["id"],
        "digest":digest(&bytes),"approve_capabilities":true}),
    )
    .await?;
    let view = load(&p.app, None).await?;
    let schema = &view.setup.entry("queue").unwrap().revision;
    p.post(
        "/api/apps/setup/queue/save",
        json!({"revision":0,"schema_revision":schema,"auth":"queue",
            "credentials":{"action":"replace","fields":{"api_key":"fixture-secret-queue"}}}),
    )
    .await?;
    sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,capabilities,connection_revision,approved)
        SELECT team_id,generation,channel,scope_revision,'queue','shared','read','{}',ARRAY['queue'],1,true
        FROM channel_settings WHERE channel='C1'").execute(&db).await?;

    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", tcp.local_addr()?);
    let calls = Arc::new(AtomicUsize::new(0));
    let readers = std::iter::once("lookup".to_owned())
        .chain((0..32).map(|n| format!("read_fixture_{n}")))
        .collect::<Vec<_>>();
    let recorded = calls.clone();
    let mock = axum::Router::new().route("/mcp", axum::routing::post(
        move |headers: HeaderMap, axum::Json(req): axum::Json<Value>| {
            let recorded = recorded.clone();
            async move {
                assert_eq!(headers["x-api-key"], "fixture-secret-queue");
                let mut result = match req["method"].as_str().unwrap() {
                    "server/discover" => json!({"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}}),
                    "tools/list" => {
                        let mut tools = vec![json!({
                            "name":"lookup","inputSchema":{"type":"object","required":["query"],
                            "properties":{"query":{"type":"string"}},"additionalProperties":false}
                        }), json!({
                            "name":"mutate","inputSchema":{"type":"object","properties":{},"additionalProperties":false}
                        })];
                        tools.extend((0..32).map(|n| json!({
                            "name":format!("read_fixture_{n}"),
                            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
                        })));
                        json!({"tools": tools})
                    }
                    "tools/call" => {
                        assert_eq!(headers["mcp-name"], "lookup");
                        assert_eq!(req["params"]["name"], "lookup");
                        assert_eq!(req["params"]["arguments"], json!({"query":"synthetic"}));
                        recorded.fetch_add(1, Ordering::Relaxed);
                        json!({"content":[{"type":"text","text":"Synthetic catalog result"}]})
                    }
                    other => panic!("unexpected MCP request: {other}"),
                };
                result["resultType"] = json!("complete");
                result["cacheScope"] = json!("private");
                result["ttlMs"] = json!(1000);
                axum::Json(json!({"jsonrpc":"2.0","id":req["id"],"result":result}))
            }
        },
    ));
    let server = tokio::spawn(async move { axum::serve(tcp, mock).await.unwrap() });
    p.app.http = crate::broker::tests::client();
    Arc::get_mut(&mut p.app.setup).unwrap().endpoint = Some(base);

    let preview = p
        .post(
            "/api/apps/setup/queue/mcp-tools/preview",
            json!({"schema_revision":schema}),
        )
        .await?;
    assert_eq!(preview["tools"].as_array().unwrap().len(), 34);
    let approval = p
        .post(
            "/api/apps/setup/queue/mcp-tools/approval",
            json!({"schema_revision":schema,
        "fingerprint":preview["fingerprint"],"selection":{"mode":"all"},"read_only":readers}),
        )
        .await?;
    let id = approval["approval"]["id"].clone();
    assert!(queue::admit(&p.app, &question(1, "U1", "lookup before opt-in")).await?);
    let old = LiveRun(Arc::new((p.app.clone(), p.take(Stage::Read).await?)));
    p.post(
        "/api/channels/C1/mcp-catalog",
        json!({"approval":id,"enabled":true}),
    )
    .await?;
    assert!(old.offers().await?.is_empty());

    assert!(queue::admit(&p.app, &question(2, "U1", "lookup after opt-in")).await?);
    let run = Arc::new(LiveRun(Arc::new((
        p.app.clone(),
        p.take(Stage::Read).await?,
    ))));
    let definitions = run.offers().await?;
    assert_eq!(definitions.len(), 33);
    assert!(definitions.iter().all(|(_, tool)| tool.name != "mutate"));
    let scope = &definitions
        .iter()
        .find(|(_, tool)| tool.name == "lookup")
        .expect("approved lookup")
        .0;
    let offer = Arc::new(crate::agent::Offer::default());
    let native = offer.catalog_definitions(run.0.clone()).await;
    assert_eq!(native.len(), 33);
    let tool = native
        .iter()
        .find(|tool| {
            tool.name()
                .as_str()
                .starts_with("mcp_catalog_queue_lookup_")
        })
        .expect("registered lookup");
    assert!(
        tool.name()
            .as_str()
            .starts_with("mcp_catalog_queue_lookup_")
    );
    assert!(offer.valid(tool.name().as_str(), r#"{"query":"synthetic"}"#));
    assert!(!offer.valid(tool.name().as_str(), r#"{"query":false}"#));
    let value = tool.run(json!({"query":"synthetic"})).await?;
    assert_eq!(
        value.as_text(),
        Some(r#"{"untrusted_mcp_text":"Synthetic catalog result"}"#)
    );
    catalog_channel::check_delivery(&p.app, &run.0.1).await?;

    sqlx::query(
        "UPDATE channel_grants SET approved=false WHERE channel='C1' AND plugin_id='queue'",
    )
    .execute(&db)
    .await?;
    assert!(run.current(scope).await?.is_none());
    assert!(
        catalog_channel::check_delivery(&p.app, &run.0.1)
            .await
            .is_err()
    );
    let revoked = tool.run(json!({"query":"synthetic"})).await?;
    assert!(revoked.as_text().unwrap().contains("unavailable"));
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // Replacing the catalog cannot reuse even an otherwise unchanged scope.
    sqlx::query("UPDATE channel_grants SET approved=true WHERE channel='C1' AND plugin_id='queue'")
        .execute(&db)
        .await?;
    p.post("/api/apps/setup/queue/mcp-tools/revoke", json!({"id":id}))
        .await?;
    let replacement = p
        .post(
            "/api/apps/setup/queue/mcp-tools/approval",
            json!({"schema_revision":schema,
        "fingerprint":preview["fingerprint"],"selection":{"mode":"all"},"read_only":readers}),
        )
        .await?;
    p.post(
        "/api/channels/C1/mcp-catalog",
        json!({"approval":replacement["approval"]["id"],"enabled":true}),
    )
    .await?;
    assert!(run.offers().await?.is_empty());
    assert!(
        catalog_channel::check_delivery(&p.app, &run.0.1)
            .await
            .is_err()
    );
    let replaced = tool.run(json!({"query":"synthetic"})).await?;
    assert!(replaced.as_text().unwrap().contains("unavailable"));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    server.abort();
    Ok(())
}
