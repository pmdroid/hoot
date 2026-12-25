//! The channel's Sandbox permission through the real dashboard router.
use super::*;
use crate::auth;
use axum::http::Method;

async fn call(
    app: &App,
    headers: &HeaderMap,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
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
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

async fn audited(app: &App) -> Result<Vec<(String, String, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT actor,action,reason FROM audit_log
         WHERE operation='Sandbox.Configure' ORDER BY id",
    )
    .fetch_all(&app.db)
    .await?)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn only_an_admin_turns_the_channel_sandbox_on_and_other_settings_never_do(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    let admin = auth::test_headers(&p.app, "U1").await;
    let member = auth::test_headers(&p.app, "U2").await;
    let path = "/api/channels/C1/sandbox";

    // Off by default, for members and admins alike, and scratch only.
    let (status, access) = call(
        &p.app,
        &member,
        Method::GET,
        "/api/channels/C1/access",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{access}");
    assert_eq!(access["admin"], false);
    assert_eq!(access["sandbox"]["enabled"], false);
    assert_eq!(access["sandbox"]["revision"], 0);
    assert_eq!(access["sandbox"]["mode"], "scratch");
    assert_eq!(access["sandbox"]["repository"], false);
    assert!(
        ["ready", "missing", "unusable"].contains(&access["sandbox"]["host"].as_str().unwrap()),
        "{access}"
    );

    // Turning on image generation does not turn on the sandbox.
    let (status, images) = call(
        &p.app,
        &admin,
        Method::POST,
        "/api/channels/C1/image-generation",
        Some(json!({"revision": access["image_generation"]["revision"], "enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{images}");

    // A member is refused, the refusal is audited, and nothing changes.
    let (status, denied) = call(
        &p.app,
        &member,
        Method::POST,
        path,
        Some(json!({"revision": 0, "enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert!(denied.to_string().contains("Only a Hoot admin"), "{denied}");
    let (_, access) = call(&p.app, &admin, Method::GET, "/api/channels/C1/access", None).await;
    assert_eq!(access["admin"], true);
    assert_eq!(access["sandbox"]["enabled"], false);
    assert_eq!(access["sandbox"]["revision"], 0);

    // Unknown fields, a forged channel and a malformed body change nothing.
    let (status, _) = call(
        &p.app,
        &admin,
        Method::POST,
        path,
        Some(json!({"revision": 0, "enabled": true, "repository": "owner/repo"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &p.app,
        &admin,
        Method::POST,
        "/api/channels/C999/sandbox",
        Some(json!({"revision": 0, "enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // An admin turns it on against the revision they saw.
    let (status, on) = call(
        &p.app,
        &admin,
        Method::POST,
        path,
        Some(json!({"revision": 0, "enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{on}");
    assert_eq!(on["enabled"], true);
    assert_eq!(on["revision"], 1);
    let (_, access) = call(
        &p.app,
        &member,
        Method::GET,
        "/api/channels/C1/access",
        None,
    )
    .await;
    assert_eq!(access["sandbox"]["enabled"], true);
    assert_eq!(access["sandbox"]["revision"], 1);

    // A stale dashboard cannot undo a newer save.
    let (status, stale) = call(
        &p.app,
        &admin,
        Method::POST,
        path,
        Some(json!({"revision": 0, "enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");

    // Turning it off again raises the revision once more, so a run offered
    // the sandbox before the change can no longer use it.
    let (status, off) = call(
        &p.app,
        &admin,
        Method::POST,
        path,
        Some(json!({"revision": 1, "enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["enabled"], false);
    assert_eq!(off["revision"], 2);

    assert_eq!(
        audited(&p.app).await?,
        [
            (
                "U2".to_owned(),
                "access.deny".to_owned(),
                Some("not_admin".to_owned())
            ),
            (
                "U1".to_owned(),
                "channel.sandbox.on".to_owned(),
                Some("admin".to_owned())
            ),
            (
                "U1".to_owned(),
                "access.deny".to_owned(),
                Some("stale_revision".to_owned())
            ),
            (
                "U1".to_owned(),
                "channel.sandbox.off".to_owned(),
                Some("admin".to_owned())
            ),
        ]
    );
    // The other channel was never touched.
    let other: (bool, i64) = sqlx::query_as(
        "SELECT sandbox,sandbox_revision FROM channel_settings WHERE channel<>'C1' LIMIT 1",
    )
    .fetch_optional(&p.app.db)
    .await?
    .unwrap_or((false, 0));
    assert_eq!(other, (false, 0));
    Ok(())
}
