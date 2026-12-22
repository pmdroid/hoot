use super::*;
use crate::{
    broker::{oauth, store::Store},
    settings::grants::PgStore,
};
use axum::{Json, routing::post};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use std::{collections::HashMap, sync::atomic::AtomicUsize};

const CONNECT: &str = "/api/apps/setup/example/connect";
const CALLBACK: &str = "https://hoot.example/auth/plugins/example/callback";
const RESOURCE: &str = "https://api.example.example/mcp/support";

async fn install(db: PgPool) -> Result<(Pilot, Value)> {
    let mut p = Pilot::new(db).await?;
    let mut data: Value =
        serde_json::from_slice(include_bytes!("../../../tests/fixtures/mcp.hoot"))?;
    let m = &mut data["manifest.json"];
    let registration = json!({"issuer":"https://auth.example.example/oauth2","source":"explicit",
        "registration_endpoint":"https://auth.example.example/oauth2/register","token_endpoint_auth_method":"none"});
    let access = &mut m["access"]["plugins"][0];
    access["origins"] = json!([
        "https://api.example.example",
        "https://auth.example.example"
    ]);
    access["credential"]["registration"] = registration.clone();
    let setup = &mut m["setup"]["plugins"][0];
    setup["auth"][0]["oauth"] =
        json!({"registration":registration,"scopes":["mcp","offline_access"],"write_scopes":[]});
    let revision = settings::setup::manifest::revision(setup)?;
    setup["revision"] = json!(revision);
    let bytes = serde_json::to_vec(&data)?;
    let staged = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(&bytes)}),
        )
        .await?;
    p.post("/api/apps/installs",json!({"action":"approve","id":staged["id"],"digest":digest(&bytes),"approve_capabilities":true})).await?;
    let view = load(&p.app, None).await?;
    let revision = &view.setup.entry("example").unwrap().revision;
    p.app.http = crate::broker::tests::client();
    Ok((
        p,
        json!({"revision":0,"auth":"example","schema_revision":revision,"callback":CALLBACK,"values":{"gateway":"support"}}),
    ))
}

async fn serve(p: &mut Pilot, mock: axum::Router) -> Result<tokio::task::JoinHandle<()>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    p.app.broker_endpoint = Some(format!("http://{}", listener.local_addr()?));
    Ok(tokio::spawn(async move {
        axum::serve(listener, mock).await.unwrap()
    }))
}

async fn login(app: &App, headers: &HeaderMap, result: Value) -> Result<HashMap<String, String>> {
    let mut request = Request::get(result["location"].as_str().unwrap()).body(Body::empty())?;
    request.headers_mut().extend(headers.clone());
    let response = web::router(app.clone()).oneshot(request).await?;
    let location = response.headers()[header::LOCATION].to_str()?;
    assert!(!location.contains("private-"));
    Ok(url::Url::parse(location)?
        .query_pairs()
        .into_owned()
        .collect())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_registration_login_and_refresh(db: PgPool) -> Result<()> {
    let (mut p, connect) = install(db.clone()).await?;
    p.post("/api/admins", json!({"action":"add","actor":"U2"}))
        .await?;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let challenge = Arc::new(std::sync::Mutex::new(String::new()));
    let expected = challenge.clone();
    let mock = axum::Router::new()
        .route("/oauth2/register",post(move |Json(mut body):Json<Value>| async move {
            calls.fetch_add(1,Ordering::SeqCst);
            assert_eq!(body,json!({"client_name":"Hoot","redirect_uris":[CALLBACK],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}));
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            body["client_id"]=json!("public-id");
            body["client_secret"]=json!("private-secret");
            body["registration_access_token"]=json!("private-management-token");
            (StatusCode::CREATED,Json(body))
        }))
        .route("/oauth2/token",post(move |body:axum::body::Bytes| {
            let expected = expected.lock().unwrap().clone();
            async move {
                let form:HashMap<_,_>=url::form_urlencoded::parse(&body).into_owned().collect();
                assert_eq!(form["client_id"],"public-id");
                assert_eq!(form["resource"],RESOURCE);
                assert!(!form.contains_key("client_secret"));
                if form["grant_type"]=="authorization_code" {
                    assert_eq!(form["redirect_uri"],CALLBACK);
                    assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),expected);
                    Json(json!({"access_token":"initial","refresh_token":"rotate","expires_in":3600}))
                } else {
                    assert_eq!(form["grant_type"],"refresh_token");
                    assert_eq!(form["refresh_token"],"rotate");
                    Json(json!({"access_token":"renewed","expires_in":3600}))
                }
            }
        }))
        .route("/mcp/support",post(|headers:HeaderMap,Json(req):Json<Value>| async move {
            assert_eq!(headers["authorization"],"Bearer renewed");
            Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"tools":[{"name":"lookup"}]}}))
        }));
    // Without a mock the approved issuer must resolve to a public address.
    let issuer = "auth.example.example";
    crate::egress::fake_dns::answer(issuer, &["10.0.0.7"]);
    let view = load(&p.app, None).await?;
    let direct = view.installed["example"].broker(&p.app, "example", None);
    let error = oauth::registration::Request::new(&direct, "example", &p.app.config.public_url)?
        .send()
        .await
        .unwrap_err();
    assert!(error.is::<crate::egress::Refused>());
    assert_eq!(crate::egress::fake_dns::lookups(issuer), 1);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let server = serve(&mut p, mock).await?;
    let mut replica = p.app.clone();
    replica.db = PgPool::connect_with((*db.connect_options()).clone()).await?;
    let other = auth::test_headers(&replica, "U2").await;
    let (a, b) = tokio::try_join!(
        p.post(CONNECT, connect.clone()),
        dashboard(&replica, &other, CONNECT, Some(connect), StatusCode::OK)
    )?;
    let first = login(&replica, &p.headers, a).await?;
    let second = login(&p.app, &other, b).await?;
    assert_ne!(first["state"], second["state"]);
    for params in [&first, &second] {
        assert_eq!(params["client_id"], "public-id");
        assert_eq!(params["resource"], RESOURCE);
        assert_eq!(params["code_challenge_method"], "S256");
    }
    *challenge.lock().unwrap() = first["code_challenge"].clone();
    let encrypted: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM plugin_oauth_clients")
        .fetch_one(&db)
        .await?;
    assert!(!String::from_utf8_lossy(&encrypted).contains("private-"));
    let view = load(&replica, None).await?;
    let broker = view.installed["example"]
        .broker(&replica, "example", None)
        .with_rewrite(replica.broker_endpoint.as_ref().unwrap());
    let session = auth::require(&replica, &p.headers, false).await.unwrap();
    oauth::finish(
        &broker,
        "example",
        &session.id,
        &first["state"],
        "code",
        &replica.config.public_url,
    )
    .await?;
    let store = PgStore(p.app.clone());
    let mut grant: Value = serde_json::from_str(&store.grant("example", "shared").await?.unwrap())?;
    assert_eq!(grant["writes"], false);
    grant["expires"] = json!(0);
    store
        .save_grant("example", "shared", &grant.to_string())
        .await?;
    broker
        .setup_read("example", "shared", "list", json!({}), None)
        .await?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM channel_grants WHERE plugin_id='example' AND approved)"
        )
        .fetch_one(&db)
        .await?
    );
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn uncertain_registration_requires_reconciliation_and_preserves_manual_client(
    db: PgPool,
) -> Result<()> {
    let (mut p, mut connect) = install(db.clone()).await?;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let server=serve(&mut p,axum::Router::new().route("/oauth2/register",post(move || async move {
        calls.fetch_add(1,Ordering::SeqCst);
        (StatusCode::CREATED,Json(json!({"client_id":"wrong","redirect_uris":["https://other.example/"],"client_secret":"private-secret"})))
    }))).await?;
    for _ in 0..2 {
        let failure = dashboard(
            &p.app,
            &p.headers,
            CONNECT,
            Some(connect.clone()),
            StatusCode::BAD_REQUEST,
        )
        .await?;
        assert!(!failure.to_string().contains("private-"));
        sqlx::query("UPDATE plugin_oauth_clients SET started_at=now()-interval '1 day'")
            .execute(&db)
            .await?;
    }
    connect["fields"] = json!({"client_id":"recovered"});
    dashboard(
        &p.app,
        &p.headers,
        CONNECT,
        Some(connect.clone()),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    connect["reviewed_client"] = json!(true);
    p.post(CONNECT, connect.clone()).await?;
    connect["revision"] = json!(1);
    connect["fields"] = Value::Null;
    let next = p.post(CONNECT, connect).await?;
    assert_eq!(
        login(&p.app, &p.headers, next).await?["client_id"],
        "recovered"
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
    Ok(())
}
