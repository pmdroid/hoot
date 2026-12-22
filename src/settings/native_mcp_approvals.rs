//! Review exact native MCP inventories. No channel authorization is created.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Body, native_mcp, parse};
use crate::{
    ApiError, App, audit, auth,
    broker::mcp::{
        catalog_review::{self, Selection},
        native_policy::NativePolicy,
    },
};

type Private = Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError>;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/apps/mcp-connections/{id}/approval",
            // Two 512-name sets can exceed the dashboard's general limit.
            get(active)
                .post(approve)
                .layer(DefaultBodyLimit::max(160 * 1024)),
        )
        .route(
            "/api/apps/mcp-connections/{id}/approval/revoke",
            post(revoke),
        )
}

fn private(body: Value) -> Private {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

fn changed() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "MCP connection or tool catalog changed. Discover the tools again.",
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approve {
    revision: i64,
    fingerprint: String,
    selection: Selection,
    #[serde(default)]
    read_only: Vec<String>,
    // Parsed separately so a malformed policy gets a specific error.
    #[serde(default)]
    policy: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revoke {
    id: Uuid,
}

#[derive(Serialize, sqlx::FromRow)]
struct Approval {
    id: Uuid,
    revision: i64,
    fingerprint: String,
    tool_count: i32,
    read_count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub(super) struct Binding {
    pub(super) endpoint: String,
    pub(super) instance: String,
    preview_actor: String,
}

/// Caller checks the current dashboard admin in the same transaction. Only
/// that OAuth grant's authenticated actor can review its available tools.
pub(super) async fn binding(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    app: &App,
    actor: &auth::Session,
    id: Uuid,
    revision: i64,
) -> Result<Binding, ApiError> {
    sqlx::query_as(
        "SELECT endpoint,credential_instance AS instance,COALESCE(oauth_actor,'') AS preview_actor
         FROM native_mcp_catalog_current_connections
         WHERE team_id=$1 AND generation=$2 AND id=$3 AND revision=$4
           AND (oauth_actor IS NULL OR oauth_actor=$5)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .bind(revision)
    .bind(&actor.actor)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(changed)
}

impl Binding {
    pub(super) fn fingerprint(
        &self,
        app: &App,
        id: Uuid,
        revision: i64,
        tools: &[catalog_review::Tool],
    ) -> anyhow::Result<String> {
        catalog_review::fingerprint(
            tools,
            &json!({
                "native_catalog":"v1",
                "workspace":app.config.team_id,
                "generation":app.config.generation,
                "connection":id,
                "revision":revision,
                "endpoint":self.endpoint,
                "credential_instance":self.instance
            }),
        )
    }
}

async fn active(State(app): State<App>, Path(id): Path<Uuid>, headers: HeaderMap) -> Private {
    let actor = auth::require(&app, &headers, false).await?;
    let approval: Option<Approval> = sqlx::query_as(
        "SELECT id,revision,fingerprint,tool_count,read_count
         FROM native_mcp_catalog_current_approvals
         WHERE team_id=$1 AND generation=$2 AND connection_id=$3
           AND (oauth_actor IS NULL OR oauth_actor=$4)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .bind(&actor.actor)
    .fetch_optional(&app.db)
    .await?;
    private(json!({"approval":approval}))
}

async fn approve(
    State(app): State<App>,
    Path(connection): Path<Uuid>,
    headers: HeaderMap,
    body: Body<Approve>,
) -> Private {
    let actor = Arc::new(auth::require(&app, &headers, true).await?);
    let request = parse(body)?;
    if request.revision < 1
        || request.fingerprint.len() != 64
        || !request
            .fingerprint
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(ApiError::bad(
            "Invalid MCP catalog fingerprint or revision.",
        ));
    }
    let policy: NativePolicy = match request.policy {
        None | Some(Value::Null) => NativePolicy::default(),
        Some(value) => serde_json::from_value(value).map_err(|_| {
            ApiError::bad(
                "The connection policy has an unknown field or a value of the wrong type.",
            )
        })?,
    };
    policy.check_limits().map_err(ApiError::bad)?;
    // Never accept schemas from the caller or perform network I/O in a tx.
    let (preview, pin) =
        native_mcp::fetch_preview(app.clone(), actor.clone(), connection, request.revision).await?;
    if preview.fingerprint != request.fingerprint {
        return Err(changed());
    }
    let (reviewed, read_count) = catalog_review::select(
        &preview.tools,
        request.selection,
        request.read_only,
    )
    .map_err(|_| {
        ApiError::bad("Choose distinct discovered tools and mark reads only from that selection.")
    })?;
    policy
        .validate(
            reviewed.iter().filter_map(|tool| tool.read_name()),
            reviewed.iter().filter_map(|tool| tool.write_name()),
        )
        .map_err(ApiError::bad)?;
    let approval = Approval {
        id: Uuid::new_v4(),
        revision: request.revision,
        fingerprint: preview.fingerprint,
        tool_count: reviewed.len() as i32,
        read_count: read_count as i32,
    };
    let snapshot = serde_json::to_vec(&json!({
        "connection":connection,"revision":approval.revision,"endpoint":pin.endpoint,
        "credential_instance":pin.instance,"fingerprint":approval.fingerprint,"tools":reviewed,
        "policy":policy
    }))
    .map_err(anyhow::Error::from)?;
    if snapshot.len() > 549_960 {
        return Err(ApiError::bad(
            "The selected MCP catalog is too large to approve.",
        ));
    }
    let encrypted =
        crate::visuals::seal(&app.config, approval.id, "native_mcp_catalog/v1", &snapshot)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &actor).await?;
    if binding(&mut tx, &app, &actor, connection, request.revision).await? != pin {
        return Err(changed());
    }
    sqlx::query(
        "DELETE FROM native_mcp_catalog_approvals a
         WHERE a.team_id=$1 AND a.generation=$2 AND a.connection_id=$3
           AND a.preview_actor=$4 AND NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals c WHERE c.id=a.id)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(connection)
    .bind(&pin.preview_actor)
    .execute(&mut *tx)
    .await?;
    let rows = sqlx::query(
        "INSERT INTO native_mcp_catalog_approvals
          (id,team_id,generation,connection_id,revision,endpoint,credential_instance,
           fingerprint,tool_count,read_count,actor,key_id,snapshot,preview_actor)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
         ON CONFLICT(team_id,generation,connection_id,preview_actor) DO NOTHING",
    )
    .bind(approval.id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(connection)
    .bind(approval.revision)
    .bind(&pin.endpoint)
    .bind(&pin.instance)
    .bind(&approval.fingerprint)
    .bind(approval.tool_count)
    .bind(approval.read_count)
    .bind(&actor.actor)
    .bind(&app.config.key_id)
    .bind(encrypted)
    .bind(&pin.preview_actor)
    .execute(&mut *tx)
    .await?;
    if rows.rows_affected() != 1 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Revoke the existing MCP tool approval before replacing it.",
        ));
    }
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM native_mcp_catalog_current_approvals WHERE id=$1)",
    )
    .bind(approval.id)
    .fetch_one(&mut *tx)
    .await?;
    if !current {
        return Err(changed());
    }
    audit(
        &mut tx,
        &app.config.team_id,
        &actor.actor,
        "native_mcp.catalog_approved",
    )
    .await?;
    tx.commit().await?;
    private(json!({"approval":approval,"policy":policy}))
}

async fn revoke(
    State(app): State<App>,
    Path(connection): Path<Uuid>,
    headers: HeaderMap,
    body: Body<Revoke>,
) -> Private {
    let actor = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &actor).await?;
    let rows = sqlx::query(
        "DELETE FROM native_mcp_catalog_approvals
         WHERE team_id=$1 AND generation=$2 AND connection_id=$3 AND id=$4
           AND preview_actor IN ('',$5)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(connection)
    .bind(request.id)
    .bind(&actor.actor)
    .execute(&mut *tx)
    .await?;
    if rows.rows_affected() != 1 {
        return Err(changed());
    }
    audit(
        &mut tx,
        &app.config.team_id,
        &actor.actor,
        "native_mcp.catalog_revoked",
    )
    .await?;
    tx.commit().await?;
    private(json!({"revoked":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixtures, web};
    use axum::{
        body::{Body as RouterBody, to_bytes},
        http::Request,
    };
    use sqlx::PgPool;
    use tower::ServiceExt;

    async fn request(
        app: &App,
        actor: &str,
        path: &str,
        method: &str,
        payload: Option<Value>,
        csrf: bool,
    ) -> anyhow::Result<axum::response::Response> {
        let (cookie, token) = auth::fixture_session(app, actor).await?;
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, &app.config.public_url)
            .header(header::CONTENT_TYPE, "application/json");
        if csrf {
            request = request.header("x-csrf-token", token);
        }
        let body = payload.map_or_else(RouterBody::empty, |value| {
            RouterBody::from(value.to_string())
        });
        Ok(web::router(app.clone())
            .oneshot(request.body(body)?)
            .await?)
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_mcp_catalog_admin_can_review_and_revoke_exact_receipt(
        db: PgPool,
    ) -> anyhow::Result<()> {
        use axum::{http::Method, response::IntoResponse, routing::any};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let mut app = fixtures::app(db.clone()).await;
        let claimed = request(&app, "U1", "/api/claim", "POST", Some(json!({})), true).await?;
        assert_eq!(claimed.status(), StatusCode::NO_CONTENT);

        // Synthetic network peer. The route still resolves the saved exact
        // HTTPS settings, workspace egress and credentials for every frame.
        let drift = Arc::new(AtomicBool::new(false));
        let upstream_denies = Arc::new(AtomicBool::new(false));
        let server_denies = upstream_denies.clone();
        let page_reads = Arc::new(AtomicUsize::new(0));
        let empty = Arc::new(AtomicBool::new(false));
        let server_empty = empty.clone();
        let server_drift = drift.clone();
        let server_reads = page_reads.clone();
        let peer = Router::new().route(
            "/mcp",
            any(move |method: Method, headers: HeaderMap, body: axum::body::Bytes| {
                let empty = server_empty.clone();
                let drift = server_drift.clone();
                let denies = server_denies.clone();
                let page_reads = server_reads.clone();
                async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-native-secret");
                    if denies.load(Ordering::SeqCst) {
                        return (StatusCode::UNAUTHORIZED, "synthetic private upstream text")
                            .into_response();
                    }
                    if method != Method::POST {
                        return StatusCode::METHOD_NOT_ALLOWED.into_response();
                    }
                    let rpc: Value = serde_json::from_slice(&body).unwrap();
                    let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                    match rpc["method"].as_str() {
                        Some("server/discover") => StatusCode::BAD_REQUEST.into_response(),
                        Some("initialize") => (
                            [("Mcp-Session-Id","fixture-catalog-session")],
                            Json(reply(json!({
                                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                "serverInfo":{"name":"fixture","version":"1"}
                            }))),
                        ).into_response(),
                        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
                        Some("tools/list") => {
                            assert_eq!(headers["mcp-session-id"],"fixture-catalog-session");
                            page_reads.fetch_add(1, Ordering::SeqCst);
                            if empty.load(Ordering::SeqCst) {
                                return Json(reply(json!({"tools":[]}))).into_response();
                            }
                            let read = if drift.load(Ordering::SeqCst) {"changed"} else {"get_item"};
                            Json(reply(json!({"tools":[
                                {"name":read,"description":"Lookup item","inputSchema":{"type":"object","additionalProperties":false}},
                                {"name":"write_item","description":"Not a read","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}
                            ]}))).into_response()
                        }
                        other => panic!("unexpected remote catalog request {other:?}"),
                    }
                }
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let fixture = format!("http://{}/mcp", socket.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(socket, peer).await.unwrap() });
        Arc::get_mut(&mut app.setup)
            .expect("unique setup fixture")
            .endpoint = Some(fixture);

        let base = "/api/apps/mcp-connections";
        let saved = request(
            &app,
            "U1",
            base,
            "POST",
            Some(json!({
                "display_name":"Native fixture", "endpoint":"https://mcp.example.com/mcp",
                "auth":{"kind":"headers","names":["authorization"]},
                "credentials":{"authorization":"Bearer fixture-native-secret"}
            })),
            true,
        )
        .await?;
        assert_eq!(saved.status(), StatusCode::OK);
        let saved: Value = serde_json::from_slice(&to_bytes(saved.into_body(), 8192).await?)?;
        let connection: Uuid = serde_json::from_value(saved["connection"]["id"].clone())?;
        let discover = format!("{base}/{connection}/discover");
        let catalog = format!("{base}/{connection}/approval");
        assert!(
            saved["connection"]["icon"].is_null(),
            "a custom endpoint is unbranded"
        );
        let listed = || async {
            let response = request(&app, "U1", base, "GET", None, false).await?;
            assert_eq!(response.status(), StatusCode::OK);
            let listed: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?)?;
            assert!(!listed.to_string().contains("fixture-native-secret"));
            Ok::<Value, anyhow::Error>(listed["connections"][0]["discovery"].clone())
        };
        assert!(listed().await?.is_null());

        let forbidden = request(&app, "U2", &catalog, "GET", None, false).await?;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        // Verify that workspace egress still gates the synthetic override.
        sqlx::query("INSERT INTO workspace_network_rules(team_id,generation,origin) VALUES ($1,$2,'https://other.example.com')")
            .bind(&app.config.team_id).bind(app.config.generation).execute(&db).await?;
        let blocked = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(blocked.status(), StatusCode::BAD_REQUEST);
        assert_eq!(page_reads.load(Ordering::SeqCst), 0);
        assert_eq!(listed().await?, "failed");
        sqlx::query("DELETE FROM workspace_network_rules WHERE team_id=$1 AND generation=$2")
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .execute(&db)
            .await?;

        upstream_denies.store(true, Ordering::SeqCst);
        let rejected = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let rejected: Value = serde_json::from_slice(&to_bytes(rejected.into_body(), 1024).await?)?;
        assert_eq!(
            rejected,
            json!({"error":"MCP tools could not be listed for this connection."})
        );
        upstream_denies.store(false, Ordering::SeqCst);

        let preview = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(preview.status(), StatusCode::OK);
        let preview: Value = serde_json::from_slice(&to_bytes(preview.into_body(), 8192).await?)?;
        assert_eq!(preview["tools"][0]["name"], "get_item");
        assert_eq!(
            preview["tools"][1]["untrusted_annotations"]["readOnlyHint"],
            true
        );

        assert_eq!(listed().await?, "tools");
        empty.store(true, Ordering::SeqCst);
        let none = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(none.status(), StatusCode::OK);
        assert_eq!(listed().await?, "empty");
        empty.store(false, Ordering::SeqCst);

        // A workspace policy revision and a rotated secret both invalidate
        // discovery status even before another remote request is attempted.
        sqlx::query("UPDATE workspace SET network_revision=network_revision+1 WHERE team_id=$1")
            .bind(&app.config.team_id)
            .execute(&db)
            .await?;
        assert!(listed().await?.is_null());
        let refreshed = request(
            &app,
            "U1",
            &discover,
            "POST",
            Some(json!({"revision":1})),
            true,
        )
        .await?;
        assert_eq!(refreshed.status(), StatusCode::OK);
        assert_eq!(listed().await?, "tools");
        let nonce: Vec<u8> =
            sqlx::query_scalar("SELECT nonce FROM native_mcp_connections WHERE id=$1")
                .bind(connection)
                .fetch_one(&db)
                .await?;
        sqlx::query(
            "UPDATE native_mcp_connections SET nonce=decode(repeat('21',24),'hex') WHERE id=$1",
        )
        .bind(connection)
        .execute(&db)
        .await?;
        assert!(listed().await?.is_null());
        // Restore the synthetic connection's original encrypted nonce for the
        // catalog approval half of this regression.
        sqlx::query("UPDATE native_mcp_connections SET nonce=$2 WHERE id=$1")
            .bind(connection)
            .bind(nonce)
            .execute(&db)
            .await?;
        let fingerprint = preview["fingerprint"].as_str().unwrap().to_owned();
        let input = json!({"revision":1,"fingerprint":fingerprint,
            "selection":{"mode":"all"},"read_only":["get_item"]});

        // The API must use the current catalog, not the client-side result.
        drift.store(true, Ordering::SeqCst);
        let stale_preview =
            request(&app, "U1", &catalog, "POST", Some(input.clone()), true).await?;
        assert_eq!(stale_preview.status(), StatusCode::CONFLICT);
        drift.store(false, Ordering::SeqCst);
        // A policy can only name "*" or a selected tool, and is checked
        // structurally before any catalog request.
        let with_policy = |policy: Value| {
            let mut input = input.clone();
            input["policy"] = policy;
            input
        };
        for (policy, message, fetched) in [
            (
                json!({"tools":{"*":{"arguments":[{"pointer":"/id","oneOf":["a"]}]}}}),
                "The connection policy has an unknown field or a value of the wrong type.",
                false,
            ),
            (
                json!({"tools":{"*":{"result":{"max_text_bytes":40000}}}}),
                "max_text_bytes must be between 1024 and 30000.",
                false,
            ),
            (
                json!({"tools":{"write_item":{"result":{"reject_binary":true}}}}),
                "A write tool's policy entry cannot have a result rule.",
                true,
            ),
            (
                json!({"tools":{"unselected_item":{}}}),
                "Connection policy entries must be \"*\" or a selected tool.",
                true,
            ),
        ] {
            let before = page_reads.load(Ordering::SeqCst);
            let rejected = request(
                &app,
                "U1",
                &catalog,
                "POST",
                Some(with_policy(policy)),
                true,
            )
            .await?;
            assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
            let rejected: Value =
                serde_json::from_slice(&to_bytes(rejected.into_body(), 1024).await?)?;
            assert_eq!(rejected, json!({ "error": message }));
            assert_eq!(
                page_reads.load(Ordering::SeqCst),
                before + usize::from(fetched)
            );
        }
        let policy = json!({"tools":{
            "*":{"result":{"max_text_bytes":4096,"reject_binary":true}},
            "get_item":{"arguments":[{"pointer":"/id","one_of":["a","b"]}]}
        }});
        let approved = request(
            &app,
            "U1",
            &catalog,
            "POST",
            Some(with_policy(policy)),
            true,
        )
        .await?;
        assert_eq!(approved.status(), StatusCode::OK);
        let created: Value = serde_json::from_slice(&to_bytes(approved.into_body(), 8192).await?)?;
        let approval: Uuid = serde_json::from_value(created["approval"]["id"].clone())?;
        assert_eq!(
            created["approval"],
            json!({
                "id":approval,"revision":1,"fingerprint":fingerprint,"tool_count":2,"read_count":1
            })
        );
        let saved_policy = json!({"tools":{
            "*":{"arguments":[],"result":{"drop":[],"max_text_bytes":4096,"reject_binary":true}},
            "get_item":{"arguments":[{"pointer":"/id","required":false,"one_of":["a","b"],"deny":[]}],"result":null}
        }});
        assert_eq!(created["policy"], saved_policy);
        let (key_id, snapshot): (String, Vec<u8>) =
            sqlx::query_as("SELECT key_id,snapshot FROM native_mcp_catalog_approvals WHERE id=$1")
                .bind(approval)
                .fetch_one(&db)
                .await?;
        let opened = crate::visuals::open(
            &app.config,
            &key_id,
            approval,
            "native_mcp_catalog/v1",
            &snapshot,
        )?;
        let exact: Value = serde_json::from_slice(&opened)?;
        assert_eq!(exact["connection"], json!(connection));
        assert_eq!(exact["endpoint"], "https://mcp.example.com/mcp");
        assert_eq!(
            exact["tools"][0]["tool"]["input_schema"]["additionalProperties"],
            false
        );
        assert_eq!(exact["tools"][0]["access"], "read");
        assert_eq!(exact["tools"][1]["access"], "write");
        assert_eq!(exact["policy"], saved_policy);
        let grants: i64 =
            sqlx::query_scalar("SELECT count(*) FROM channel_grants WHERE team_id=$1")
                .bind(&app.config.team_id)
                .fetch_one(&db)
                .await?;
        assert_eq!(grants, 0);
        // Nonempty preview, empty preview, post-policy refresh, stale approval,
        // two rejected policies, successful approval.
        assert_eq!(page_reads.load(Ordering::SeqCst), 7);

        let available = request(&app, "U1", &catalog, "GET", None, false).await?;
        assert_eq!(available.status(), StatusCode::OK);
        assert_eq!(available.headers()[header::CACHE_CONTROL], "no-store");
        let body: Value = serde_json::from_slice(&to_bytes(available.into_body(), 8192).await?)?;
        assert_eq!(body, json!({"approval":created["approval"]}));

        let revoke = format!("{catalog}/revoke");
        let no_csrf = request(
            &app,
            "U1",
            &revoke,
            "POST",
            Some(json!({"id":approval})),
            false,
        )
        .await?;
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
        let stale = request(
            &app,
            "U1",
            &revoke,
            "POST",
            Some(json!({"id":Uuid::new_v4()})),
            true,
        )
        .await?;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        let deleted = request(
            &app,
            "U1",
            &revoke,
            "POST",
            Some(json!({"id":approval})),
            true,
        )
        .await?;
        assert_eq!(deleted.status(), StatusCode::OK);
        let afterwards = request(&app, "U1", &catalog, "GET", None, false).await?;
        let body: Value = serde_json::from_slice(&to_bytes(afterwards.into_body(), 8192).await?)?;
        assert_eq!(body, json!({"approval":null}));
        let native_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM native_mcp_connections WHERE id=$1")
                .bind(connection)
                .fetch_one(&db)
                .await?;
        assert_eq!(native_count, 1);
        server.abort();
        Ok(())
    }
}
