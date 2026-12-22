//! Archives produced by the SDK CLI's queue scaffold. The second release
//! changes tool guidance, setup summary and two Markdown bodies.
use super::*;
use crate::{
    registry::{apply, load, skills},
    tools::{INVOCATION_VERSION, Invocation},
};
use sha2::{Digest, Sha256};

const FIRST: &[u8] = include_bytes!("../registry/queue.hoot");
const SECOND: &[u8] = include_bytes!("../registry/queue-new.hoot");
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn request(action: &str, expected: i64) -> Value {
    json!({"actor":"operator","action":action,"expected":expected,"plugin":"queue"})
}

fn release(action: &str, expected: i64, new: bool) -> Value {
    let mut r = request(action, expected);
    r["file"] = json!(if new {
        "src/registry/queue-new.hoot"
    } else {
        "src/registry/queue.hoot"
    });
    r["publisher"] = json!("sdk-fixture");
    r["reviewed_digest"] = json!(digest(if new { SECOND } else { FIRST }));
    r["approval"] = json!({"version":1,"plugins":{"queue":{"origins":["https://api.queue.example"],
        "operations":{"alerts":"read","items":"read"},"credential":{"kind":"api_key","headers":["X-Api-Key"]}}}});
    r
}

async fn rebuild_registry(db: &PgPool) -> Result<()> {
    sqlx::raw_sql(include_str!(
        "../../migrations/rollback/0083_archive_release_identity.sql"
    ))
    .execute(db)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../migrations/rollback/0040_mcp_discovery.sql"
    ))
    .execute(db)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../migrations/rollback/0031_plugin_updates.sql"
    ))
    .execute(db)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../migrations/rollback/0026_plugin_registry.sql"
    ))
    .execute(db)
    .await?;
    sqlx::raw_sql(include_str!("../../migrations/0026_plugin_registry.sql"))
        .execute(db)
        .await?;
    sqlx::raw_sql(include_str!("../../migrations/0031_plugin_updates.sql"))
        .execute(db)
        .await?;
    sqlx::raw_sql(include_str!("../../migrations/0040_mcp_discovery.sql"))
        .execute(db)
        .await?;
    sqlx::raw_sql(include_str!(
        "../../migrations/0083_archive_release_identity.sql"
    ))
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn upgrade_embedded(app: &App) -> Result<()> {
    let db = &app.db;
    let before = "SELECT jsonb_build_array(
        (SELECT jsonb_agg(to_jsonb(c) ORDER BY provider) FROM connection_credentials c),
        (SELECT jsonb_agg(to_jsonb(g)-'updated_at' ORDER BY channel,plugin_id,operation) FROM channel_grants g))";
    let saved: Value = sqlx::query_scalar(before).fetch_one(db).await?;
    rebuild_registry(db).await?;
    let old = include_bytes!("../../tests/fixtures/github-8ed7874.json");
    sqlx::query("INSERT INTO plugin_versions VALUES($1,'github',$2,$3,'embedded',$2,'embedded',true,'null')")
        .bind(&app.config.team_id).bind(digest(old)).bind(old.as_slice()).execute(db).await?;
    sqlx::query("INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'enabled' FROM plugin_versions")
        .execute(db).await?;
    initialize(app).await?;
    initialize(app).await?;
    let upgraded: bool = sqlx::query_scalar("SELECT state='enabled' AND revision=2 AND epoch=2 AND digest<>$1 FROM plugin_installations WHERE plugin_id='github'")
        .bind(digest(old)).fetch_one(db).await?;
    assert!(upgraded);
    assert_eq!(
        saved,
        sqlx::query_scalar::<_, Value>(before).fetch_one(db).await?
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn registry_upgrade_and_tombstones(db: PgPool) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    p.connected().await?;
    let read = "SELECT jsonb_agg(to_jsonb(g)-'updated_at' ORDER BY plugin_id,operation) FROM channel_grants g";
    let old: Value = sqlx::query_scalar(read).fetch_one(&db).await?;
    let credentials =
        "SELECT jsonb_agg(to_jsonb(c) ORDER BY provider) FROM connection_credentials c";
    let encrypted: Value = sqlx::query_scalar(credentials).fetch_one(&db).await?;
    assert!(queue::admit(&p.app, &question(1, "U1", "investigate")).await?);
    rebuild_registry(&db).await?;
    initialize(&p.app).await?;
    assert_eq!(
        old,
        sqlx::query_scalar::<_, Value>(read).fetch_one(&db).await?
    );
    assert_eq!(
        encrypted,
        sqlx::query_scalar::<_, Value>(credentials)
            .fetch_one(&db)
            .await?
    );
    let job = p.take(Stage::Read).await?;
    let before = queue::live_workspace(&p.app, &job).await?;
    let mut change = request("remove", 1);
    let id = before.approved().next().unwrap().plugin.clone();
    assert_eq!(skills(&p.app, &job, &id).await?["plugin"], id);
    change["plugin"] = json!(id);
    apply(&p.app, &change.to_string()).await?;
    let b = fixtures::app(db.clone()).await;
    settings::check(&b).await?;
    let active = load(&b, None).await?;
    assert!(active.setup.entry(&id).is_none());
    assert!(active.tools.registry.get(&id).is_err());
    assert!(
        !queue::live_workspace(&b, &job)
            .await?
            .approved()
            .any(|g| g.plugin == id)
    );
    change["action"] = json!("enable");
    change["expected"] = json!(2);
    apply(&b, &change.to_string()).await?;
    assert!(
        !queue::live_workspace(&p.app, &job)
            .await?
            .approved()
            .any(|g| g.plugin == id)
    );
    assert!(
        sqlx::query("UPDATE plugin_versions SET payload='bad'")
            .execute(&db)
            .await
            .is_err()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn untrusted_and_failed_activation(db: PgPool) -> Result<()> {
    let a = fixtures::app(db.clone()).await;
    let mut invalid = release("install", 0, false);
    invalid["approval"]["plugins"]["queue"]["origins"] = json!([]);
    assert!(apply(&a, &invalid.to_string()).await.is_err());
    let mut untrusted = release("install", 0, false);
    untrusted["reviewed_digest"] = Value::Null;
    apply(&a, &untrusted.to_string()).await?;
    assert!(apply(&a, &request("enable", 1).to_string()).await.is_err());
    assert!(load(&a, None).await?.installed.is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_history WHERE plugin_id='queue'")
            .fetch_one(&db)
            .await?,
        1
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn replicas_pin_retries_and_revoke_without_notifications(db: PgPool) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    let a = &p.app;
    let mut b = fixtures::app(PgPool::connect_with((*db.connect_options()).clone()).await?).await;
    b.http = crate::broker::tests::client();
    b.slack = p.slack.clone();
    let mut listener = sqlx::postgres::PgListener::connect_with(&db).await?;
    listener.listen("hoot_plugins").await?;
    apply(a, &release("install", 0, false).to_string()).await?;
    let msg = tokio::time::timeout(std::time::Duration::from_secs(3), listener.recv()).await??;
    assert_eq!(
        serde_json::from_str::<Value>(msg.payload())?,
        json!(["T1", "queue", 1])
    );
    drop(listener);
    let start = load(&b, None).await?;
    let schema = &start.setup.entry("queue").unwrap().revision;
    p.post(
        "/api/apps/setup/queue/save",
        json!({"revision":0,"schema_revision":schema,"auth":"queue",
        "credentials":{"action":"replace","fields":{"api_key":"fixture-secret-queue"}}}),
    )
    .await?;
    sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,capabilities,connection_revision,approved)
        SELECT team_id,generation,channel,scope_revision,'queue','shared','read','{}',ARRAY['queue'],1,true FROM channel_settings WHERE channel='C1'").execute(&db).await?;
    assert!(queue::admit(a, &question(1, "U1", "check items")).await?);
    let job = queue::claim(a).await?.unwrap();
    let first = &start.installed["queue"];
    let abandoned = first.broker(a, "queue", Some((&job, crate::Access::Read)));
    abandoned.plan("queue", "items", json!({})).await?;
    let stable = skills(&b, &job, "queue").await?;
    let update = release("update", 1, true).to_string();
    let (x, y) = tokio::join!(apply(a, &update), apply(&b, &update));
    assert_ne!(x.is_ok(), y.is_ok(), "{x:?} {y:?}");
    let fresh = load(&b, None).await?;
    let second = &fresh.installed["queue"];
    assert_eq!(second.digest, digest(SECOND));
    assert_ne!(fresh.setup.entry("queue").unwrap().revision, *schema);
    for id in ["queue/overview", "queue/backlog"] {
        assert_ne!(stable["bodies"][id], fresh.skills["queue"]["bodies"][id]);
    }
    sqlx::query("UPDATE queue_runs SET lease_until=now()-interval '1 second' WHERE id=$1")
        .bind(job.id)
        .execute(&db)
        .await?;
    let retry = queue::claim(&b).await?.unwrap();
    assert_eq!(retry.id, job.id);
    assert!(abandoned.plan("queue", "items", json!({})).await.is_err());
    assert!(
        second
            .broker(&b, "queue", Some((&retry, crate::Access::Read)))
            .plan("queue", "items", json!({}))
            .await
            .is_err()
    );
    assert_eq!(skills(&b, &retry, "queue").await?, stable);
    let pinned = load(&b, Some(&retry)).await?;

    let live = queue::live_workspace(&b, &retry).await?;
    let offer = pinned.tools.offer(&live);
    for id in ["queue/overview", "queue/backlog"] {
        assert!(offer.guidance().contains(id));
        assert!(
            !offer
                .guidance()
                .contains(stable["bodies"][id].as_str().unwrap())
        );
    }
    drop(offer);
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", tcp.local_addr()?);
    let router = axum::Router::new().route(
        "/items",
        axum::routing::get(|h: HeaderMap| async move {
            assert_eq!(h["X-Api-Key"], "fixture-secret-queue");
            axum::Json(json!({"items":[1,2]}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
    b.broker_endpoint = Some(base.clone());
    b.tools = pinned.tools.clone();
    let setup = second.broker(&b, "queue", None).with_rewrite(&base);
    assert_eq!(
        setup
            .setup_read("queue", "shared", "items", json!({}), None)
            .await?,
        json!({"count":2})
    );
    let call = Invocation {
        plugin: "queue".into(),
        tool: "queue_items".into(),
        operation: "items".into(),
        revision: digest(FIRST),
        version: INVOCATION_VERSION,
        connection: Some("shared".into()),
        args: json!({}),
        capabilities: vec!["queue".into()],
        writes: false,
    };
    let mut rollback = request("rollback", 2);
    rollback["target"] = json!(digest(FIRST));
    let rollback = rollback.to_string();
    let (result, changed) =
        tokio::join!(worker::plugin(&b, &retry, &call, None), apply(a, &rollback));
    changed?;
    assert!(
        setup
            .setup_read("queue", "shared", "items", json!({}), None)
            .await
            .is_err()
    );
    assert_eq!(
        result
            .map_err(|_| anyhow::anyhow!("broker execution failed"))?
            .data,
        json!({"count":2})
    );
    assert_eq!(load(&b, None).await?.skills["queue"], stable);
    apply(a, &request("disable", 3).to_string()).await?;
    assert!(worker::plugin(&b, &retry, &call, None).await.is_err());
    assert!(skills(&b, &retry, "queue").await.is_err());
    let restarted = fixtures::app(db).await;
    assert!(
        !load(&restarted, None)
            .await?
            .installed
            .contains_key("queue")
    );
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_to_another_publisher_needs_fresh_review(db: PgPool) -> Result<()> {
    let a = fixtures::app(db).await;
    apply(&a, &release("install", 0, false).to_string()).await?;
    let mut update = release("update", 1, true);
    update["publisher"] = json!("replacement");
    update["reviewed_digest"] = Value::Null;
    assert!(apply(&a, &update.to_string()).await.is_err());
    update["reviewed_digest"] = json!(digest(SECOND));
    apply(&a, &update.to_string()).await?;
    let mut rollback = request("rollback", 2);
    rollback["target"] = json!(digest(FIRST));
    assert!(apply(&a, &rollback.to_string()).await.is_err());
    rollback["reviewed_digest"] = json!(digest(FIRST));
    apply(&a, &rollback.to_string()).await?;
    assert_eq!(
        load(&a, None).await?.installed["queue"].digest,
        digest(FIRST)
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn replica_refuses_unsettled_write_after_parent_loss(db: PgPool) -> Result<()> {
    use crate::{
        broker::store::{Receipt, Store},
        settings::grants::PgStore,
    };
    let p = Pilot::new(db.clone()).await?;
    let b = fixtures::app(PgPool::connect_with((*db.connect_options()).clone()).await?).await;
    let receipt = Receipt {
        id: "confirmed-once",
        plugin: "queue",
        connection: "shared",
        operation: "create",
        digest: &digest(FIRST),
    };
    PgStore(p.app.clone()).begin_write(&receipt).await?;
    drop(p);
    assert!(PgStore(b).begin_write(&receipt).await.is_err());
    let states: Vec<String> = sqlx::query_scalar("SELECT status FROM plugin_write_receipts")
        .fetch_all(&db)
        .await?;
    assert_eq!(states, ["started"]);
    Ok(())
}

async fn dashboard(
    app: &App,
    headers: &HeaderMap,
    path: &str,
    body: Option<Value>,
    status: StatusCode,
) -> Result<Value> {
    let mut req = if let Some(value) = body {
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))?
    } else {
        Request::get(path).body(Body::empty())?
    };
    req.headers_mut().extend(headers.clone());
    let response = web::router(app.clone()).oneshot(req).await?;
    let actual = response.status();
    let bytes = to_bytes(response.into_body(), 128 * 1024).await?;
    let data: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(actual, status, "{path} {data}");
    Ok(data)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn dashboard_install(db: PgPool) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut p = Pilot::new(db.clone()).await?;
    let mut other =
        fixtures::app(PgPool::connect_with((*db.connect_options()).clone()).await?).await;
    other.slack = p.slack.clone();
    let local = |bytes: &[u8]| json!({"kind":"local","bytes":STANDARD.encode(bytes)});
    let stage = "/api/apps/stage";
    let installs = "/api/apps/installs";
    let (cookie, csrf) = auth::fixture_session(&p.app, "U2").await?;
    let mut rejected = p.headers.clone();
    rejected.insert(header::COOKIE, cookie.parse()?);
    rejected.insert("x-csrf-token", csrf.parse()?);
    dashboard(
        &p.app,
        &rejected,
        stage,
        Some(local(FIRST)),
        StatusCode::FORBIDDEN,
    )
    .await?;
    let mut broken = FIRST.to_vec();
    broken.push(b' ');
    dashboard(
        &p.app,
        &p.headers,
        stage,
        Some(local(&broken)),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let staged = p.post(stage, local(FIRST)).await?;
    let list = dashboard(&other, &p.headers, installs, None, StatusCode::OK).await?;
    assert_eq!(list["pending"][0]["id"], staged["id"]);
    let review = dashboard(
        &other,
        &p.headers,
        "/api/apps/review",
        Some(staged),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(review["candidate"]["skills"].as_array().unwrap().len(), 3);
    let approve = |id: &Value, bytes: &[u8]| json!({"id":id,"digest":digest(bytes),"approve_capabilities":true,"action":"approve"});
    let first = approve(&review["id"], FIRST);
    dashboard(
        &other,
        &p.headers,
        installs,
        Some(first.clone()),
        StatusCode::OK,
    )
    .await?;
    dashboard(
        &p.app,
        &p.headers,
        installs,
        Some(first),
        StatusCode::CONFLICT,
    )
    .await?;
    let view = load(&p.app, None).await?;
    let schema = &view.setup.entry("queue").unwrap().revision;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM channel_grants WHERE plugin_id='queue'")
            .fetch_one(&db)
            .await?,
        0
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let mut broader: Value = serde_json::from_slice(SECOND)?;
    broader["manifest.json"]["access"]["plugins"][0]["origins"] =
        json!(["https://api.queue.example", "https://more.example"]);
    let version = broader["manifest.json"]["version"]
        .as_str()
        .unwrap()
        .to_string();
    let bytes = serde_json::to_vec(&broader)?;
    let (tgz, sri) = crate::registry::npm::tests::package("@fixture/queue", &version, &bytes)?;
    let dist = json!({"_npmUser":{"name":"fixture"},"name":"@fixture/queue","version":version,"dist":{"integrity":sri,"tarball":format!("https://registry.npmjs.org/@fixture/queue/-/queue-{version}.tgz")}});
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = hits.clone();
    let router = axum::Router::new()
        .route(
            "/@fixture%2Fqueue/latest",
            axum::routing::get(move || async move { axum::Json(dist) }),
        )
        .route(
            &format!("/@fixture/queue/-/queue-{version}.tgz"),
            axum::routing::get(move || async move { tgz }),
        )
        .route(
            "/items",
            axum::routing::get(move |headers: HeaderMap| {
                let calls = calls.clone();
                async move {
                    assert_eq!(headers["X-Api-Key"], "fixture-secret-queue");
                    calls.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"items":[1,2]}))
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    p.app.http = crate::broker::tests::client();
    Arc::get_mut(&mut p.app.setup).unwrap().endpoint = Some(base);
    let test=p.post("/api/apps/setup/queue/test",json!({"schema_revision":schema,"auth":"queue","fields":{"api_key":"fixture-secret-queue"}})).await?;
    dashboard(&other,&p.headers,"/api/apps/setup/queue/save",Some(json!({"revision":0,"schema_revision":schema,"auth":"queue","candidate":test["candidate"]})),StatusCode::OK).await?;
    let paused = p.post("/api/settings/pause", json!({})).await?;
    let plugin = &paused["plugins"][0];
    assert_eq!(plugin["plugin"], "queue");
    assert_eq!(plugin["connection"], 1);
    let selection = json!({"id":plugin["plugin"],"revision":plugin["revision"],"connection":plugin["connection"],"access":"read"});
    let activation =
        json!({"revision":paused["revision"],"channel":"C1","sources":[],"plugins":[selection]});
    let mut duplicate = activation.clone();
    duplicate["plugins"] = json!([selection, selection]);
    dashboard(
        &p.app,
        &p.headers,
        "/api/settings/activate",
        Some(duplicate),
        StatusCode::CONFLICT,
    )
    .await?;
    let mut refused = activation.clone();
    refused["channel"] = json!("C2");
    dashboard(
        &p.app,
        &p.headers,
        "/api/settings/activate",
        Some(refused),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let shared = p.post("/api/settings/activate", activation.clone()).await?;
    assert_eq!(shared["plugins"][0]["channels"], json!(["C1"]));
    assert_eq!(shared["pending_sources"], json!(["sentry"]));
    dashboard(
        &other,
        &p.headers,
        "/api/settings/activate",
        Some(activation),
        StatusCode::CONFLICT,
    )
    .await?;
    assert!(queue::admit(&p.app, &question(1, "U1", "check items")).await?);
    let job = queue::claim(&other).await?.unwrap();
    assert!(skills(&other, &job, "queue").await.is_ok());
    p.providers.choices.lock().unwrap().extend([
        batch(&[("queue_items", json!({}))]),
        smart_reply("Two items in the queue."),
    ]);
    worker::process(&p.app, &job).await?;
    p.step(Stage::Send).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    assert!(
        p.slack
            .sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .3
            .contains("Two items")
    );
    let next = p
        .post(
            stage,
            json!({"kind":"npm","name":"@fixture/queue","version":""}),
        )
        .await?;
    let review = p.post("/api/apps/review", next.clone()).await?;
    assert_eq!(
        review["candidate"]["access"]["origins"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(review["evidence"]["account"], "fixture");
    let update = approve(&next["id"], &bytes);
    let mut denied = update.clone();
    denied["approve_capabilities"] = json!(false);
    dashboard(
        &other,
        &p.headers,
        installs,
        Some(denied),
        StatusCode::CONFLICT,
    )
    .await?;
    assert_eq!(
        load(&other, None).await?.installed["queue"].digest,
        digest(FIRST)
    );
    let connected = dashboard(
        &other,
        &p.headers,
        installs,
        Some(update.clone()),
        StatusCode::CONFLICT,
    )
    .await?;
    assert!(
        connected["error"]
            .as_str()
            .unwrap_or_default()
            .contains("Disconnect the app first"),
        "{connected}"
    );
    let setup = dashboard(
        &other,
        &p.headers,
        "/api/apps/setup/queue",
        None,
        StatusCode::OK,
    )
    .await?;
    dashboard(
        &other,
        &p.headers,
        "/api/apps/setup/queue/disconnect",
        Some(json!({"revision":setup["settings"]["revision"]})),
        StatusCode::OK,
    )
    .await?;
    let race = |app: App| {
        let mut req = Request::post(installs)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(update.to_string()))
            .unwrap();
        req.headers_mut().extend(p.headers.clone());
        web::router(app).oneshot(req)
    };
    let (a, b) = tokio::join!(race(p.app.clone()), race(other.clone()));
    let mut codes = [a.unwrap().status(), b.unwrap().status()];
    codes.sort();
    assert_eq!(codes, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM channel_grants WHERE plugin_id='queue' AND approved"
        )
        .fetch_one(&db)
        .await?,
        0
    );
    let npm = crate::registry::updates::claim(&p.app).await?.unwrap();
    assert!(crate::registry::updates::poll(&p.app, npm).await?);
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT failures FROM plugin_checks")
            .fetch_one(&db)
            .await?,
        0
    );
    let rollback = p
        .post(
            stage,
            json!({"kind":"rollback","plugin":"queue","revision":2,"digest":digest(FIRST)}),
        )
        .await?;
    dashboard(
        &other,
        &p.headers,
        installs,
        Some(approve(&rollback["id"], FIRST)),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        load(&p.app, None).await?.installed["queue"].digest,
        digest(FIRST)
    );
    dashboard(
        &other,
        &p.headers,
        installs,
        Some(json!({"action":"disable","plugin":"queue","revision":3})),
        StatusCode::OK,
    )
    .await?;
    assert!(skills(&p.app, &job, "queue").await.is_err());
    p.post(
        installs,
        json!({"action":"remove","plugin":"queue","revision":4}),
    )
    .await?;
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn dashboard_oauth_login(db: PgPool) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let p = Pilot::new(db.clone()).await?;
    let mut data: Value = serde_json::from_slice(FIRST)?;
    let m = &mut data["manifest.json"];
    let fields = json!([{"name":"client_id","kind":"text","label":"Client ID","max_bytes":128},{"name":"client_secret","kind":"secret","label":"Client secret","max_bytes":128}]);
    m["access"]["plugins"][0]["credential"] = json!({"kind":"oauth2","fields":fields,"authorization_url":"https://auth.queue.example/login","token_url":"https://auth.queue.example/token","scopes":["read"],"write_scopes":[],"pkce":true,"separator":" "});
    let setup = &mut m["setup"]["plugins"][0];
    setup["auth"][0]["kind"] = json!("oauth2");
    setup["auth"][0]["fields"] = fields;
    setup["revision"] = json!(settings::setup::manifest::revision(setup)?);
    let bytes = serde_json::to_vec(&data)?;
    let staged = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(&bytes)}),
        )
        .await?;
    p.post("/api/apps/installs",json!({"action":"approve","id":staged["id"],"digest":digest(&bytes),"approve_capabilities":true})).await?;
    let view = load(&p.app, None).await?;
    let schema = &view.setup.entry("queue").unwrap().revision;
    let description = dashboard(
        &p.app,
        &p.headers,
        "/api/apps/setup/queue",
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(description["connected"], false);
    let result=p.post("/api/apps/setup/queue/connect",json!({"revision":0,"auth":"queue","schema_revision":schema,"fields":{"client_id":"test-client","client_secret":"fixture-secret-oauth"}})).await?;
    let mut other = fixtures::app(db).await;
    other.slack = p.slack.clone();
    let mut request = Request::get(result["location"].as_str().unwrap()).body(Body::empty())?;
    request.headers_mut().extend(p.headers.clone());
    let response = web::router(other).oneshot(request).await?;
    let url = response.headers()[header::LOCATION].to_str()?;
    assert!(
        url.starts_with("https://auth.queue.example/login?")
            && url.contains("state=")
            && url.contains("code_challenge=")
            && !url.contains("fixture-secret")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn release_failover(db: PgPool) -> Result<()> {
    use crate::registry::updates::{claim, poll};
    use axum::{response::IntoResponse, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut p = Pilot::new(db.clone()).await?;
    let mut b = fixtures::app(PgPool::connect_with((*db.connect_options()).clone()).await?).await;
    b.slack = p.slack.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    for app in [&mut p.app, &mut b] {
        app.http = crate::broker::tests::client();
        Arc::get_mut(&mut app.setup).unwrap().endpoint = Some(base.clone());
    }
    let status = Arc::new(AtomicUsize::new(200));
    let mode = status.clone();
    let mut bad: Value = serde_json::from_slice(SECOND)?;
    bad["manifest.json"]["runtime"] = json!(">=99");
    let incompatible = serde_json::to_vec(&bad)?;
    let api = "https://api.github.com/repos/team/example/releases";
    let metadata = move |id: u32, version: &str, bytes: &[u8]| json!({"id":id,"url":format!("{api}/{id}"),"tag_name":version,"draft":false,"prerelease":false,"body":"New guide","assets":[{"id":id,"url":format!("{api}/assets/{id}"),"name":"plugin.hoot","state":"uploaded","digest":format!("sha256:{}",digest(bytes))}]});
    let broken = metadata(4, "v1.0.1", &incompatible);
    let router = axum::Router::new()
        .route(
            "/repos/team/example/releases/tags/v1.0.0",
            get(move || async move { axum::Json(metadata(1, "v1.0.0", FIRST)) }),
        )
        .route(
            "/repos/team/example/releases/latest",
            get(move || {
                let code = mode.load(Ordering::SeqCst);
                let broken = broken.clone();
                async move {
                    match code {
                        429 | 503 => StatusCode::from_u16(code as u16).unwrap().into_response(),
                        3 => axum::Json(metadata(3, "v1.0.1", SECOND)).into_response(),
                        4 => axum::Json(broken).into_response(),
                        _ => axum::Json(metadata(2, "v1.0.1", SECOND)).into_response(),
                    }
                }
            }),
        )
        .route(
            "/repos/team/example/releases/assets/1",
            get(|| async { FIRST }),
        )
        .route(
            "/repos/team/example/releases/assets/2",
            get(|| async { SECOND }),
        )
        .route(
            "/repos/team/example/releases/assets/3",
            get(|| async { FIRST }),
        )
        .route(
            "/repos/team/example/releases/assets/4",
            get(move || async move { incompatible }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let installs = "/api/apps/installs";
    let stage = "/api/apps/stage";
    let approve = |r: &Value, bytes: &[u8]| json!({"action":"approve","id":r["id"],"digest":digest(bytes),"approve_capabilities":true});
    let staged = p
        .post(
            stage,
            json!({"kind":"release","source":"github","name":"team/example","version":"v1.0.0"}),
        )
        .await?;
    p.post(installs, approve(&staged, FIRST)).await?;
    let expire = "UPDATE plugin_checks SET due=now()-interval '1 second'";
    let stalled = claim(&p.app).await?.unwrap();
    assert!(claim(&b).await?.is_none());
    for code in [429, 503, 3, 4] {
        status.store(code, Ordering::SeqCst);
        sqlx::query(expire).execute(&db).await?;
        assert!(poll(&b, claim(&b).await?.unwrap()).await?);
        assert!(claim(&p.app).await?.is_none());
        assert_eq!(
            load(&p.app, None).await?.installed["queue"].digest,
            digest(FIRST)
        );
    }
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT failures FROM plugin_checks")
            .fetch_one(&db)
            .await?,
        4
    );
    status.store(200, Ordering::SeqCst);
    for _ in 0..2 {
        sqlx::query(expire).execute(&db).await?;
        assert!(poll(&b, claim(&b).await?.unwrap()).await?);
    }
    status.store(503, Ordering::SeqCst);
    assert!(!poll(&p.app, stalled).await?);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_notices")
            .fetch_one(&db)
            .await?,
        1
    );
    for app in [&p.app, &b] {
        let list = dashboard(app, &p.headers, installs, None, StatusCode::OK).await?;
        let item = &list["installed"][0];
        assert_eq!(item["version"], "1.0.0");
        assert_eq!(item["update"]["version"], "1.0.1");
        assert_eq!(item["update"]["failed"], false);
    }
    let next = p
        .post(
            stage,
            json!({"kind":"update","plugin":"queue","revision":1,"digest":digest(SECOND)}),
        )
        .await?;
    let review = p.post("/api/apps/review", next.clone()).await?;
    assert_ne!(review["candidate"]["bodies"], review["prior"]["bodies"]);
    p.post(installs, approve(&next, SECOND)).await?;
    assert_eq!(
        load(&b, None).await?.installed["queue"].digest,
        digest(SECOND)
    );
    let back = p
        .post(
            stage,
            json!({"kind":"rollback","plugin":"queue","revision":2,"digest":digest(FIRST)}),
        )
        .await?;
    p.post(installs, approve(&back, FIRST)).await?;
    assert_eq!(
        load(&b, None).await?.installed["queue"].digest,
        digest(FIRST)
    );
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn embedded_read_upgrade_keeps_grants_and_secrets(db: PgPool) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    let grants = "SELECT jsonb_agg(to_jsonb(g)-'updated_at' ORDER BY plugin_id,operation) FROM channel_grants g";
    let keys = "SELECT jsonb_agg(to_jsonb(c) ORDER BY provider) FROM connection_credentials c";
    let before: Value = sqlx::query_scalar(grants).fetch_one(&db).await?;
    let encrypted: Value = sqlx::query_scalar(keys).fetch_one(&db).await?;
    rebuild_registry(&db).await?;
    let payload = include_bytes!("../../tests/fixtures/sentry-8ed7874.json").as_slice();
    let old = digest(payload);
    sqlx::query("INSERT INTO plugin_versions VALUES ('T1','sentry',$1,$2,'embedded',$1,'embedded',true,'null')").bind(&old).bind(payload).execute(&db).await?;
    sqlx::query("INSERT INTO plugin_installations VALUES ('T1','sentry',$1,1,1,'enabled')")
        .bind(&old)
        .execute(&db)
        .await?;
    initialize(&p.app).await?;
    initialize(&p.app).await?;
    let (version, revision, epoch, state): (String, i64, i64, String) = sqlx::query_as(
        "SELECT digest,revision,epoch,state FROM plugin_installations WHERE plugin_id='sentry'",
    )
    .fetch_one(&db)
    .await?;
    assert_ne!(version, old);
    assert_eq!((revision, epoch, state.as_str()), (2, 2, "enabled"));
    assert_eq!(
        before,
        sqlx::query_scalar::<_, Value>(grants)
            .fetch_one(&db)
            .await?
    );
    assert_eq!(
        encrypted,
        sqlx::query_scalar::<_, Value>(keys).fetch_one(&db).await?
    );
    p.ask(1, "U1", "sentry 5m").await?;
    assert_eq!(p.providers.reads.lock().unwrap().len(), 1);
    Ok(())
}

/// Poll a run from a spawned task's shallow stack. The guide load adds a Rig
/// round, which pushes this large debug test future past the default stack.
async fn spawned(app: &App, job: &Job) -> Result<()> {
    let (app, job) = (app.clone(), job.clone());
    tokio::spawn(async move { worker::process(&app, &job).await }).await?
}

/// Built with the packaged CLI via `hoot init example --mcp` and `hoot build`.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn installed_mcp_gateway_is_bound_to_the_admin_approved_channel(db: PgPool) -> Result<()> {
    use crate::broker::oauth;
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut p = Pilot::new(db.clone()).await?;
    let mut archive: Value =
        serde_json::from_slice(include_bytes!("../../tests/fixtures/mcp.hoot"))?;
    let pixels = vec![128_u8; 64 * 64 * 4];
    archive["icon.rgba"] = json!(STANDARD.encode(&pixels));
    archive["manifest.json"]["hashes"]["icon.rgba"] = json!(digest(&pixels));
    let bytes = &serde_json::to_vec(&archive)?;
    let staged = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(bytes)}),
        )
        .await?;
    p.post("/api/apps/installs",json!({"action":"approve","id":staged["id"],"digest":digest(bytes),"approve_capabilities":true})).await?;
    let view = load(&p.app, None).await?;
    let schema = &view.setup.entry("example").unwrap().revision;
    assert_eq!(
        view.setup.entry("example").unwrap().raw["icon"],
        archive["icon.rgba"]
    );
    let apps = crate::registry::dashboard::installed_apps(&p.app).await?;
    assert_eq!(
        apps.iter().find(|v| v["plugin"] == "example").unwrap()["icon"],
        archive["icon.rgba"]
    );
    let connect = json!({"revision":0,"auth":"example","schema_revision":schema,"fields":{"client_id":"public-test"},"values":{"gateway":"support"}});
    let result = p
        .post("/api/apps/setup/example/connect", connect.clone())
        .await?;
    let mut request = Request::get(result["location"].as_str().unwrap()).body(Body::empty())?;
    request.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(request).await?;
    let url = url::Url::parse(response.headers()[header::LOCATION].to_str()?)?;
    let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(
        params["resource"],
        "https://api.example.example/mcp/support"
    );
    let session: String =
        sqlx::query_scalar("SELECT session_id FROM plugin_oauth_state WHERE plugin_id='example'")
            .fetch_one(&db)
            .await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let challenge = Arc::new(std::sync::Mutex::new(params["code_challenge"].clone()));
    let expected = challenge.clone();
    let next_auth = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let need_login = next_auth.clone();
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first_list = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mock=axum::Router::new()
        .route("/oauth2/token",axum::routing::post(move |body:axum::body::Bytes| { let challenge=expected.lock().unwrap().clone(); async move {
            let form:std::collections::HashMap<_,_>=url::form_urlencoded::parse(&body).into_owned().collect();
            assert!(!form.contains_key("client_secret"));
            assert_eq!(form["resource"],"https://api.example.example/mcp/support");
            assert_eq!(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),challenge);
            axum::Json(json!({"access_token":"access-1","refresh_token":"refresh-1","expires_in":3600}))
        }}))
        .route("/v1/auth/status",axum::routing::get(move |headers:HeaderMap, uri:axum::http::Uri| {
            let attempt=checks.fetch_add(1,Ordering::Relaxed);
            async move {
                assert_eq!(headers["authorization"],"Bearer status-secret");
                assert_eq!(uri.query(),Some("id=extra&include_token=false"));
                if attempt==0 {axum::Json(json!({"status":"pending","id":"extra"}))}
                else {axum::Json(json!({"status":"completed","id":"connection-id"}))}
            }
        }))
        .route("/mcp/support",axum::routing::post(move |headers:HeaderMap,axum::Json(r):axum::Json<Value>| {
            let first_list=first_list.clone();
            let need_login=need_login.clone();
            async move {
            assert_eq!(headers["authorization"],"Bearer access-1");
            assert_eq!(headers["mcp-protocol-version"],"2026-07-28");
            assert_eq!(headers["mcp-method"],r["method"].as_str().unwrap());
            assert_eq!(r["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"],json!({"elicitation":{"url":{}}}));
            if r["params"]["name"]=="login" && !r["params"]["requestState"].is_null() {
                assert_eq!(r["params"]["requestState"],"sensitive-marker");
                assert_eq!(r["params"]["inputResponses"],json!({"extra":{"action":"accept"}}));
                return axum::Json(json!({"jsonrpc":"2.0","id":r["id"],"result":{"ok":true}}));
            }
            if r["method"]=="tools/list" && !r["params"]["requestState"].is_null(){
                assert_eq!(r["params"]["requestState"],"sensitive-marker");
                assert_eq!(r["params"]["inputResponses"],json!({"extra":{"action":"accept"}}));
                return axum::Json(json!({"jsonrpc":"2.0","id":r["id"],"result":{"tools":[{"name":"resumed_tool"}]}}));
            }
            if need_login.swap(false,Ordering::SeqCst) || r["params"]["name"]=="login" || (r["method"]=="tools/list" && first_list.swap(false,std::sync::atomic::Ordering::SeqCst)) {
                return axum::Json(json!({"jsonrpc":"2.0","id":r["id"],"result":{"resultType":"input_required","inputRequests":{"extra":{"method":"elicitation/create","params":{"mode":"url","elicitationId":"extra","message":"sensitive-marker","url":"https://api.example.example/authorize?token=login-secret"}}},"requestState":"sensitive-marker"}}));
            }
            if r["method"]=="tools/call" {
                assert_eq!(headers["mcp-name"],r["params"]["name"].as_str().unwrap());
                assert!(matches!(r["params"]["name"].as_str(),Some("create"|"lookup"|"search")));
                return axum::Json(json!({"jsonrpc":"2.0","id":r["id"],"result":{"ok":true}}));
            }
            assert_eq!(r["method"],"tools/list");
            assert!(!headers.contains_key("mcp-name"));
            assert_eq!(r["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],"2026-07-28");
            axum::Json(json!({"jsonrpc":"2.0","id":r["id"],"result":{"tools":[{"name":"login","inputSchema":{"type":"object"}},{"name":"lookup","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},{"name":"search","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}]}}))
        }}));
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    p.app.http = crate::broker::tests::client();
    let broker = view.installed["example"]
        .broker(&p.app, "example", None)
        .with_rewrite(&base);

    oauth::finish(
        &broker,
        "example",
        &session,
        &params["state"],
        "code",
        &p.app.config.public_url,
    )
    .await?;
    drop(broker);
    Arc::get_mut(&mut p.app.setup).unwrap().endpoint = Some(base.clone());
    let test = json!({"schema_revision":schema,"auth":"example"});
    let reply = p.post("/api/apps/setup/example/test", test.clone()).await?;
    assert_eq!(
        reply,
        json!({"ok":false,"authorization_urls":["https://api.example.example/authorize?token=login-secret"]})
    );
    assert_eq!(
        p.post("/api/apps/setup/example/test", test).await?["ok"],
        true
    );
    let activation = json!({"revision":workspace(&p.app).await?.revision,"channel":"C1","plugin":{"id":"example","revision":1,"connection":1}});
    p.post("/api/settings/activate", activation.clone()).await?;
    let saved:Value=sqlx::query_scalar("SELECT resource FROM channel_grants WHERE plugin_id='example' AND channel='C1' AND approved").fetch_one(&db).await?;
    assert_eq!(saved, json!({"gateway":"support"}));
    let grants = "SELECT operation,capabilities FROM channel_grants WHERE plugin_id='example' AND channel='C1' AND approved ORDER BY operation";
    let read = vec![("read".to_string(), vec!["example".to_string()])];
    assert_eq!(
        sqlx::query_as::<_, (String, Vec<String>)>(grants)
            .fetch_all(&db)
            .await?,
        read
    );
    let mut change = activation;
    change["revision"] = json!(workspace(&p.app).await?.revision);
    change["plugin"]["access"] = json!("write");
    dashboard(
        &p.app,
        &p.headers,
        "/api/settings/activate",
        Some(change.clone()),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let start = p
        .post(
            "/api/plugins/example/authorize",
            json!({"writes":true,"redirect":true}),
        )
        .await?;
    let mut request = Request::get(start["location"].as_str().unwrap()).body(Body::empty())?;
    request.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(request).await?;
    let params: std::collections::HashMap<_, _> =
        url::Url::parse(response.headers()[header::LOCATION].to_str()?)?
            .query_pairs()
            .into_owned()
            .collect();
    *challenge.lock().unwrap() = params["code_challenge"].clone();
    let broker = view.installed["example"]
        .broker(&p.app, "example", None)
        .with_rewrite(&base);
    oauth::finish(
        &broker,
        "example",
        &session,
        &params["state"],
        "code",
        &p.app.config.public_url,
    )
    .await?;
    change["revision"] = json!(workspace(&p.app).await?.revision);
    assert!(
        sqlx::query_as::<_, (String, Vec<String>)>(grants)
            .fetch_all(&db)
            .await?
            .is_empty()
    );
    p.post("/api/settings/activate", change.clone()).await?;
    let active = sqlx::query_as::<_, (String, Vec<String>)>(grants)
        .fetch_all(&db)
        .await?;
    assert_eq!(active.len(), 2);
    assert_eq!(active[0], read[0]);
    assert_eq!(active[1], ("write".into(), vec!["execute".into()]));
    assert!(queue::admit(&p.app, &question(1, "U1", "create")).await?);
    let job = queue::claim(&p.app).await?.unwrap();
    let mut worker = p.app.clone();
    worker.tools = load(&worker, Some(&job)).await?.tools.clone();
    let call = Invocation {
        plugin: "example".into(),
        tool: "example_call".into(),
        operation: "call".into(),
        revision: digest(bytes),
        version: INVOCATION_VERSION,
        connection: Some("shared".into()),
        args: json!({"name":"create"}),
        capabilities: vec!["execute".into()],
        writes: true,
    };
    let preview = worker::plugin(&worker, &job, &call, None)
        .await
        .unwrap()
        .data;
    assert!(preview["summary"].as_str().unwrap().contains("create"));
    let receipt = uuid::Uuid::new_v4();
    let result = worker::plugin(&worker, &job, &call, Some((&preview, receipt)))
        .await
        .unwrap();
    assert_eq!(result.data, json!({"ok":true}));
    assert!(
        worker::plugin(&worker, &job, &call, Some((&preview, receipt)))
            .await
            .is_err()
    );
    // The discovered name is distinct from the approved dispatcher.
    let login_alias = format!("mcp_example_login_{}", &digest(b"example/login")[..10]);
    // Preserve a real encrypted Rig checkpoint through both pauses.
    // A discovered tool is offered only once the catalog search selects it.
    p.providers.choices.lock().unwrap().extend([
        batch(&[("example_list", json!({}))]),
        batch(&[("hoot_find_mcp_tools", json!({"query":"login"}))]),
        batch(&[(&login_alias, json!({}))]),
    ]);
    spawned(&worker, &job).await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let offered = |n: usize| {
            prompts[n]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == login_alias.as_str())
        };
        let last = prompts.len() - 1;
        assert!(!offered(last - 1) && offered(last));
    }
    let send = queue::claim(&worker).await?.unwrap();
    assert!(queue::mark_sending(&worker, &send).await?);
    queue::confirm(&worker, &send, "100.000002").await?;
    let mut event = question(3, "U1", &format!("confirm {}", job.id));
    event.mention = true;
    assert!(queue::admit(&worker, &event).await?);
    let confirm = queue::claim(&worker).await?.unwrap();
    spawned(&worker, &confirm).await?;
    let (ticket, sealed): (uuid::Uuid, Vec<u8>) =
        sqlx::query_as("SELECT mcp_ticket,mcp_sealed FROM queue_runs WHERE id=$1")
            .bind(confirm.id)
            .fetch_one(&db)
            .await?;
    assert!(!String::from_utf8_lossy(&sealed).contains("sensitive-marker"));
    {
        let notices = p.slack.ephemerals.lock().unwrap();
        assert_eq!(notices.len(), 1);
        let (channel, user, text) = &notices[0];
        assert_eq!((channel, user), (&job.channel, &job.actor));
        assert!(text.contains("https://api.example.example/authorize?token=login-secret"));
        assert!(!text.contains("sensitive-marker"));
    }
    let mut click = json!({"response_url":"https://hooks.slack.com/actions/T1/A1/opaque","type":"block_actions","team":{"id":"T1"},"api_app_id":"A1","user":{"id":"U2"},
        "container":{"type":"message","is_ephemeral":true,"channel_id":"C1","thread_ts":job.root},
        "actions":[{"type":"button","action_id":"hoot_mcp_resume","block_id":format!("mcp:{ticket}"),"value":ticket}]});
    crate::worker::resume::click(&worker, &click).await?;
    assert!(queue::claim(&worker).await?.is_none());
    click["user"]["id"] = json!("U1");
    crate::worker::resume::click(&worker, &click).await?;
    let mut lookup = batch(&[("example_call", json!({"name":"lookup"}))]);
    lookup["message"]["tool_calls"][0]["id"] = json!("after_login");
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([lookup, smart_reply("The authorized step finished.")]);
    let resumed = queue::claim(&worker).await?.unwrap();
    assert_eq!(resumed.id, confirm.id);
    spawned(&worker, &resumed).await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT status FROM plugin_write_receipts WHERE receipt_id=$1"
        )
        .bind(ticket.to_string())
        .fetch_one(&db)
        .await?,
        "succeeded"
    );
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT mcp_sealed IS NULL AND edit_version=2 FROM queue_runs WHERE id=$1"
        )
        .bind(confirm.id)
        .fetch_one(&db)
        .await?
    );
    crate::worker::resume::click(&worker, &click).await?;
    let delivery = queue::claim(&worker).await?.unwrap();
    assert_eq!(delivery.stage, Stage::Send);
    spawned(&worker, &delivery).await?;
    assert!(queue::claim(&worker).await?.is_none());
    {
        let edits = p.slack.updates.lock().unwrap();
        assert!(
            edits
                .iter()
                .any(|e| e.to_string().contains("authorized step finished")),
            "missing Rig continuation"
        );
        assert_eq!(
            edits
                .iter()
                .filter(|e| e["text"] == "Signed in, continuing…")
                .count(),
            1
        );
    }
    worker.config = Arc::new(Config {
        mcp_status: Some(crate::worker::resume::Status {
            plugin: "example".into(),
            endpoint: "https://api.example.example/v1/auth/status".parse()?,
            test_url: Some(format!("{base}/v1/auth/status").parse()?),
            token: zeroize::Zeroizing::new("status-secret".into()),
        }),
        ..fixtures::config()
    });
    let mut ask = question(5, "U1", "which tools did the gateway return?");
    ask.mention = true;
    assert!(queue::admit(&worker, &ask).await?);
    let list_job = queue::claim(&worker).await?.unwrap();
    let list = Invocation {
        tool: "example_list".into(),
        operation: "list".into(),
        writes: false,
        capabilities: vec!["example".into()],
        args: json!({}),
        ..call.clone()
    };
    next_auth.store(true, Ordering::SeqCst);
    assert!(
        worker::plugin(&worker, &list_job, &list, None)
            .await
            .is_err()
    );
    assert!(list_job.paused.load(Ordering::Acquire));
    for attempt in 0..2 {
        sqlx::query("UPDATE queue_runs SET ready_at=now() WHERE id=$1")
            .bind(list_job.id)
            .execute(&db)
            .await?;
        let poll = queue::claim(&worker).await?.unwrap();
        assert_eq!(poll.id, list_job.id);
        spawned(&worker, &poll).await?;
        if attempt == 0 {
            assert!(poll.paused.load(Ordering::Acquire));
        }
    }
    let prompt = p
        .providers
        .prompts
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap()
        .to_string();
    assert!(
        prompt.contains("resumed_tool") && prompt.contains("which tools did the gateway return?")
    );
    assert!(!prompt.contains("sensitive-marker") && !prompt.contains("login-secret"));
    let send = queue::claim(&worker).await?.unwrap();
    assert_eq!(send.stage, Stage::Send);
    spawned(&worker, &send).await?;
    for (n, cancel) in [(7, true), (9, false)] {
        let mut event = question(n, "U1", "inspect the gateway");
        event.mention = true;
        assert!(queue::admit(&worker, &event).await?);
        let request = queue::claim(&worker).await?.unwrap();
        next_auth.store(true, Ordering::SeqCst);
        assert!(
            worker::plugin(&worker, &request, &list, None)
                .await
                .is_err()
        );
        let id: uuid::Uuid = sqlx::query_scalar("SELECT mcp_ticket FROM queue_runs WHERE id=$1")
            .bind(request.id)
            .fetch_one(&db)
            .await?;
        click["actions"][0]["block_id"] = json!(format!("mcp:{id}"));
        click["actions"][0]["value"] = json!(id);
        if cancel {
            click["actions"][0]["action_id"] = json!("hoot_mcp_cancel");
            crate::worker::resume::click(&worker, &click).await?;
        } else {
            sqlx::query("UPDATE queue_runs SET ready_at=now(),mcp_until=now() WHERE id=$1")
                .bind(request.id)
                .execute(&db)
                .await?;
        }
        click["actions"][0]["action_id"] = json!("hoot_mcp_resume");
        crate::worker::resume::click(&worker, &click).await?;
        let stopped = queue::claim(&worker).await?.unwrap();
        spawned(&worker, &stopped).await?;
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT mcp_sealed IS NULL AND stage='cancelled' FROM queue_runs WHERE id=$1"
            )
            .bind(request.id)
            .fetch_one(&db)
            .await?
        );
    }
    for text in ["Cancelled", "Expired"] {
        assert!(
            p.slack
                .updates
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["text"] == text && e["blocks"] == json!([]))
        );
    }
    assert!(worker.config.mcp_reads.is_empty());
    let receipts = "SELECT count(*) FROM plugin_write_receipts";
    let before: i64 = sqlx::query_scalar(receipts).fetch_one(&db).await?;
    let mut event = question(50, "U1", "Check two remote lookups");
    event.mention = true;
    assert!(queue::admit(&worker, &event).await?);
    let job = queue::claim(&worker).await?.unwrap();
    let lookup = format!("mcp_example_lookup_{}", &digest(b"example/lookup")[..10]);
    let search = format!("mcp_example_search_{}", &digest(b"example/search")[..10]);
    p.providers.choices.lock().unwrap().extend([
        batch(&[("example_list", json!({}))]),
        batch(&[("hoot_find_mcp_tools", json!({"query":"lookup search"}))]),
        batch(&[(&lookup, json!({}))]),
        batch(&[(&search, json!({}))]),
        smart_reply("Both reads completed."),
    ]);
    spawned(&worker, &job).await?;
    let send = queue::claim(&worker).await?.unwrap();
    assert!(send.proposal.is_none());
    assert!(
        send.answer
            .as_deref()
            .unwrap()
            .contains("Both reads completed")
    );
    let prompt = p.providers.prompts.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        prompt["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool" && m.to_string().contains("executed"))
            .count(),
        2
    );
    spawned(&worker, &send).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(receipts)
            .fetch_one(&db)
            .await?,
        before
    );
    let blobs: Vec<Vec<u8>> = sqlx::query_scalar("SELECT sealed FROM mcp_context WHERE run_id=$1")
        .bind(job.id)
        .fetch_all(&db)
        .await?;
    assert_eq!(blobs.len(), 3);
    assert!(
        blobs
            .iter()
            .all(|b| !String::from_utf8_lossy(b).contains("lookup"))
    );
    for (n, same_thread, known) in [(51, true, true), (52, false, true), (53, false, false)] {
        if !known {
            sqlx::query("UPDATE mcp_context SET expires_at=now() WHERE kind='catalog'")
                .execute(&db)
                .await?;
        }
        // Remembered catalog entries are retrieval-only: a follow-up is
        // offered an alias when its own words match a still-known tool.
        let mut follow = question(n, "U1", "Which lookup or search tool should I use?");
        follow.mention = true;
        follow.ts = format!("300.{n:06}");
        if !same_thread {
            follow.root = follow.ts.clone();
        }
        assert!(queue::admit(&worker, &follow).await?);
        let next = queue::claim(&worker).await?.unwrap();
        p.providers
            .choices
            .lock()
            .unwrap()
            .push_back(smart_reply("Try the lookup."));
        spawned(&worker, &next).await?;
        let prompt = p.providers.prompts.lock().unwrap().last().unwrap().clone();
        let input = prompt["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .to_string();
        assert_eq!(input.contains("known_tools"), known);
        for alias in [&lookup, &search] {
            assert_eq!(
                prompt["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t["function"]["name"] == alias.as_str()),
                known
            );
        }
        assert_eq!(input.contains("example_call → search"), same_thread);
        assert!(!input.contains("sensitive-marker"));
        let send = queue::claim(&worker).await?.unwrap();
        spawned(&worker, &send).await?;
    }
    for mode in ["read", "disabled", "read"] {
        change["revision"] = json!(workspace(&p.app).await?.revision);
        change["plugin"]["access"] = json!(mode);
        p.post("/api/settings/activate", change.clone()).await?;
        let active = sqlx::query_as::<_, (String, Vec<String>)>(grants)
            .fetch_all(&db)
            .await?;
        if mode == "disabled" {
            assert!(active.is_empty());
        } else {
            assert_eq!(active, read);
        }
    }
    assert!(
        worker::plugin(&worker, &job, &call, Some((&preview, uuid::Uuid::new_v4())))
            .await
            .is_err()
    );
    let mut next = connect;
    next["revision"] = json!(1);
    next["values"]["gateway"] = json!("sales");
    p.post("/api/apps/setup/example/connect", next).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT approved FROM channel_grants WHERE plugin_id='example' AND channel='C1'"
        )
        .fetch_one(&db)
        .await?
    );
    server.abort();
    Ok(())
}
mod registration;
mod signatures;

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn embedded_upgrade_rejects_unknown_planner_atomically(db: PgPool) -> Result<()> {
    let app = App::new(db.clone(), fixtures::config())?;
    let team = &app.config.team_id;
    sqlx::query("INSERT INTO workspace(team_id,generation) VALUES ($1,$2)")
        .bind(team)
        .bind(app.config.generation)
        .execute(&db)
        .await?;

    // Keep the entire reviewed manifest, changing only planner bytes.
    let mut old: Value =
        serde_json::from_slice(include_bytes!("../../tests/fixtures/sentry-8ed7874.json"))?;
    old["plugin.js"] = json!("/* unknown build */");
    let payload = serde_json::to_vec(&old)?;
    let previous = digest(&payload);
    sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
        VALUES ($1,'sentry',$2,$3,'embedded',$2,'embedded',true,'null')")
        .bind(team).bind(&previous).bind(payload).execute(&db).await?;
    sqlx::query("INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'enabled' FROM plugin_versions")
        .execute(&db).await?;

    let error = initialize(&app).await.unwrap_err().to_string();
    assert!(error.contains("unapproved embedded upgrade") && error.contains(&previous));
    // The message names the toolchain, because another Bun release alone
    // changes the planner bytes.
    assert!(error.contains(concat!("with Bun ", env!("HOOT_BUILD_BUN"), ";")));
    let installed: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT digest,revision,state FROM plugin_installations")
            .fetch_all(&db)
            .await?;
    assert_eq!(installed, vec![(previous, 1, "enabled".into())]);
    Ok(())
}

/// What the rollback notes rely on: an older binary starts beside a disabled
/// plugin whose planner it does not know, leaves that record alone and
/// cannot enable it.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn embedded_upgrade_leaves_a_disabled_unknown_planner_disabled(db: PgPool) -> Result<()> {
    let app = App::new(db.clone(), fixtures::config())?;
    let team = &app.config.team_id;
    sqlx::query("INSERT INTO workspace(team_id,generation) VALUES ($1,$2)")
        .bind(team)
        .bind(app.config.generation)
        .execute(&db)
        .await?;
    let mut newer: Value =
        serde_json::from_slice(include_bytes!("../../tests/fixtures/sentry-8ed7874.json"))?;
    newer["plugin.js"] = json!("/* a build this binary does not know */");
    let payload = serde_json::to_vec(&newer)?;
    let unknown = digest(&payload);
    sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
        VALUES ($1,'sentry',$2,$3,'embedded',$2,'embedded',true,'null')")
        .bind(team).bind(&unknown).bind(payload).execute(&db).await?;
    sqlx::query("INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'disabled' FROM plugin_versions")
        .execute(&db).await?;

    initialize(&app).await?;
    let sentry = "SELECT digest,revision,state FROM plugin_installations WHERE plugin_id='sentry'";
    let installed: (String, i64, String) = sqlx::query_as(sentry).fetch_one(&db).await?;
    assert_eq!(installed, (unknown.clone(), 1, "disabled".into()));
    let error = crate::registry::apply(
        &app,
        &json!({"plugin":"sentry","action":"enable","expected":1,"actor":"admin"}).to_string(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("incompatible embedded version"), "{error}");
    let installed: (String, i64, String) = sqlx::query_as(sentry).fetch_one(&db).await?;
    assert_eq!(installed, (unknown, 1, "disabled".into()));
    assert!(
        crate::registry::load(&app, None)
            .await?
            .tools
            .registry
            .get("sentry")
            .is_err()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn installed_argument_paths_bind_reviewed_ids(db: PgPool) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let p = Pilot::new(db).await?;
    let bytes = include_bytes!("../../extensions/cursor/plugin.hoot");
    let staged = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(bytes)}),
        )
        .await?;
    p.post("/api/apps/installs",json!({"action":"approve","id":staged["id"],"digest":digest(bytes),"approve_capabilities":true})).await?;
    let view = load(&p.app, None).await?;
    let plugin = &view.installed["cursor"];
    let broker = plugin.broker(&p.app, "cursor", None).scoped(&json!({}));
    let args = json!({"agent_id":"bc-first","run_id":"run-one"});
    let plan = broker.plan("cursor", "status", args.clone()).await?;
    assert!(plan.covers(&json!({})));
    assert!(!plan.covers(&json!({"agent_id":"bc-first"})));
    assert_eq!(
        plan.preview()["url"],
        "https://api.cursor.com/v1/agents/bc-first/runs/run-one"
    );
    let cancel = broker.plan("cursor", "cancel", args.clone()).await?;
    assert_eq!(
        cancel.preview()["url"],
        "https://api.cursor.com/v1/agents/bc-first/runs/run-one/cancel"
    );
    assert_ne!(
        cancel.digest(),
        broker
            .plan(
                "cursor",
                "cancel",
                json!({"agent_id":"bc-first","run_id":"run-two"})
            )
            .await?
            .digest()
    );
    for bad in ["", "../other", "%2F", "a/b", "a?b", "a#b", "..", "a\\b"] {
        assert!(
            broker
                .plan(
                    "cursor",
                    "status",
                    json!({"agent_id":"bc-first","run_id":bad})
                )
                .await
                .is_err()
        );
    }
    assert!(
        broker
            .scoped(&json!({"agent_id":"bc-first"}))
            .plan("cursor", "status", args)
            .await
            .is_err()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn installed_cloud_agent_launch_and_status(db: PgPool) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut p = Pilot::new(db.clone()).await?;
    let bytes = include_bytes!("../../extensions/cursor/plugin.hoot");
    let staged = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(bytes)}),
        )
        .await?;
    p.post("/api/apps/installs",json!({"action":"approve","id":staged["id"],"digest":digest(bytes),"approve_capabilities":true})).await?;
    let view = load(&p.app, None).await?;
    let schema = &view.setup.entry("cursor").unwrap().revision;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = starts.clone();
    let router = axum::Router::new()
        .route("/v1/models", axum::routing::get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer fixture-secret-cursor");
            axum::Json(json!({"items":[{"id":"composer-2"}]}))
        }))
        .route("/v1/agents", axum::routing::post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let calls = calls.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-secret-cursor");
                    assert_eq!(body, json!({
                        "prompt":{"text":"Fix Release CLI run 49722173130 job 153168429900 at apps/cli/src/cli.test.ts:39 and rerun the test"},
                        "repos":[{"url":"https://github.com/example/docs","startingRef":"main"}],
                        "workOnCurrentBranch":false,"autoCreatePR":true
                    }));
                    calls.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({
                        "agent":{"id":"bc-first"},
                        "run":{"agentId":"bc-first","id":"run-one","status":"CREATING"}
                    }))
                }
            }
        ))
        .route("/v1/agents/bc-first/runs/run-one", axum::routing::get(|| async {
            axum::Json(json!({
                "id":"run-one","agentId":"bc-first","status":"FINISHED","result":"Fixed the test",
                "git":{"branches":[{
                    "repoUrl":"github.com/example/docs",
                    "prUrl":"https://github.com/example/docs/pull/45"
                }]}
            }))
        }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    p.app.http = crate::broker::tests::client();
    Arc::get_mut(&mut p.app.setup).unwrap().endpoint = Some(url);
    let test=p.post("/api/apps/setup/cursor/test",json!({"schema_revision":schema,"auth":"cursor","fields":{"api_key":"fixture-secret-cursor"}})).await?;
    p.post("/api/apps/setup/cursor/save",json!({"revision":0,"schema_revision":schema,"auth":"cursor","candidate":test["candidate"]})).await?;
    let paused = p.post("/api/settings/pause", json!({})).await?;
    let plugin = &paused["plugins"][0];
    p.post("/api/settings/activate",json!({"revision":paused["revision"],"channel":"C1","sources":[],"plugins":[{"id":"cursor","revision":plugin["revision"],"connection":plugin["connection"],"access":"write"}]})).await?;
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "cursor_start_task",
        json!({"prompt":"Fix Release CLI run 49722173130 job 153168429900 at apps/cli/src/cli.test.ts:39 and rerun the test","repository":"example/docs","ref":"main"}),
    )]));
    let id = p
        .ask(1, "U2", "Use Cursor to fix Release CLI run 49722173130 job 153168429900 at apps/cli/src/cli.test.ts:39 in example/docs on main")
        .await?;
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    assert!(p.slack.sent.lock().unwrap()[0].3.contains("example/docs"));
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Started bc-first, run-one."));
    p.ask(2, "U2", &format!("confirm {id}")).await?;
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "cursor_run_status",
            json!({"agent_id":"bc-first","run_id":"run-one"}),
        )]),
        smart_reply("Done."),
    ]);
    p.ask(3, "U2", "Check bc-first run-one").await?;
    // The status read reached the model with the pull request it reported.
    let before = {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(
            prompts.last().unwrap()["messages"]
                .to_string()
                .contains("example/docs/pull/45")
        );
        prompts.len()
    };
    // Notes are saved only on an explicit request that opens the message, and
    // that turn works on the channel document alone: a note that mentions an
    // agent link offers no Cursor tool and starts no agent.
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[(
            "memory_write",
            json!({"revision":0,"markdown":"This agent link works: https://cursor.com/agents/bc-123"}),
        )]),
        smart_reply("Saved to MEMORY.md."),
    ]);
    p.ask(
        4,
        "U2",
        "remember this url works <https://cursor.com/agents/bc-123>",
    )
    .await?;
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert!(
        p.slack
            .sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .3
            .contains("Saved to MEMORY.md.")
    );
    let scope = crate::notes::Scope::channel(&p.app, "C1").unwrap();
    let mut conn = p.app.db.acquire().await?;
    let doc = scope.read(&p.app, &mut conn).await.unwrap();
    assert_eq!(
        (doc.revision, doc.markdown.as_str()),
        (1, "This agent link works: https://cursor.com/agents/bc-123")
    );
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), before + 3);
    for request in &prompts[before..before + 2] {
        let names: Vec<_> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"memory_write"), "{names:?}");
        assert!(
            names.iter().all(|name| name.starts_with("memory_")),
            "{names:?}"
        );
    }
    assert!(!serde_json::to_string(&*prompts)?.contains("fixture-secret-cursor"));
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn installed_paws_confirms_issue_creation_and_reports_status(db: PgPool) -> Result<()> {
    use crate::paws_webhooks::{self, ISSUE, issue_event, send_fixture_event};
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut p = Pilot::new(db.clone()).await?;
    let notification_config = Arc::new(paws_webhooks::fixture_settings());
    p.app.paws_notifications = Some(notification_config.clone());
    let bytes = include_bytes!("../../tests/fixtures/paws-actions-1.7.0.hoot").to_vec();
    let local = |bytes: &[u8]| json!({"kind":"local","bytes":STANDARD.encode(bytes)});
    let staged = p.post("/api/apps/stage", local(&bytes)).await?;
    let review = p.post("/api/apps/review", staged).await?;
    let approve = |review: &Value| json!({"action":"approve","id":review["id"],"digest":review["digest"],"approve_capabilities":true});
    let bind = |review: &Value, origin: &str| json!({"id":review["id"],"destination":{"origin":origin,"digest":review["digest"]}});
    assert_eq!(review["destinationField"]["label"], "Paws server URL");
    for (path, request) in [
        ("/api/apps/installs", approve(&review)),
        (
            "/api/apps/review",
            bind(&review, "https://paws.example.test/wrong"),
        ),
    ] {
        dashboard(
            &p.app,
            &p.headers,
            path,
            Some(request),
            StatusCode::BAD_REQUEST,
        )
        .await?;
    }
    let unresolved = review;
    let review = p
        .post(
            "/api/apps/review",
            bind(&unresolved, "https://paws.example.test"),
        )
        .await?;
    assert!(review["destinationField"].is_null());
    assert_eq!(review["evidence"]["templateDigest"], digest(&bytes));
    assert_ne!(review["digest"], unresolved["digest"]);
    dashboard(
        &p.app,
        &p.headers,
        "/api/apps/installs",
        Some(approve(&unresolved)),
        StatusCode::CONFLICT,
    )
    .await?;
    let installed_digest = review["digest"].as_str().unwrap().to_owned();
    let origin = &review["candidate"]["access"]["origins"][0];
    assert_eq!(origin, "https://paws.example.test");
    assert_eq!(
        review["candidate"]["access"]["operations"]["create"]["access"],
        "write"
    );
    assert!(!load(&p.app, None).await?.installed.contains_key("paws"));
    let not_installed = dashboard(
        &p.app,
        &p.headers,
        "/api/apps/setup/paws",
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert!(!not_installed.to_string().contains("credential"));
    p.post("/api/apps/installs", approve(&review)).await?;
    let view = load(&p.app, None).await?;
    let schema = &view.setup.entry("paws").unwrap().revision;
    // The generic origin also feeds the merged notification setup declaration;
    // resolving it must not depend on an integration key or an env subscription.
    {
        let mut setup_app = p.app.clone();
        setup_app.paws_notifications = None;
        let notification = dashboard(
            &setup_app,
            &p.headers,
            "/api/apps/paws/notifications",
            None,
            StatusCode::OK,
        )
        .await?;
        assert_eq!(notification, json!({"state":"available"}));
        // The setup code never leaves for a destination that is not public.
        crate::egress::fake_dns::answer("paws.example.test", &["10.0.0.5"]);
        let refused = dashboard(
            &setup_app,
            &p.headers,
            "/api/apps/paws/notifications",
            Some(json!({"setupToken":format!("paws-whs1.01ARZ3NDEKTSV4RRFFQ69G5FAV.{}", "a".repeat(43))})),
            StatusCode::BAD_GATEWAY,
        )
        .await?;
        assert!(
            refused
                .to_string()
                .contains("must be a public HTTPS address")
        );
        assert_eq!(crate::egress::fake_dns::lookups("paws.example.test"), 1);
    }
    let starts = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let writes = starts.clone();
    let consent = Arc::new(std::sync::Mutex::new(Value::Null));
    let starts_consent = consent.clone();
    let exchanges_consent = consent.clone();
    let user_grant = "G".repeat(43);
    let creates_grant = user_grant.clone();
    let revokes_grant = user_grant.clone();
    let revokes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let revoke_calls = revokes.clone();
    let live_link = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let check_link = live_link.clone();
    let check_grant = user_grant.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let router = axum::Router::new()
        .route("/api/integrations/hoot/v1/connection", axum::routing::get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer fixture-secret-paws");
            axum::Json(json!({"ok":true}))
        }))
        .route("/api/integrations/hoot/v1/links/start", axum::routing::post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let state = starts_consent.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-secret-paws");
                    assert_eq!(body.as_object().unwrap().len(), 2);
                    assert!(body.get("actor").is_none());
                    *state.lock().unwrap() = body;
                    axum::Json(json!({"authorization_url": format!("https://paws.example.test/api/integrations/hoot/v1/links/authorize/{}", "A".repeat(43))}))
                }
            }
        ))
        .route("/api/integrations/hoot/v1/links/exchange", axum::routing::post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let state = exchanges_consent.clone();
                async move {
                    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
                    assert_eq!(headers["authorization"], "Bearer fixture-secret-paws");
                    assert_eq!(body.as_object().unwrap().len(), 2);
                    assert_eq!(body["code"], "C".repeat(43));
                    let verifier = body["code_verifier"].as_str().unwrap();
                    assert_eq!(state.lock().unwrap()["code_challenge"], URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())));
                    axum::Json(json!({
                        "user_grant": "G".repeat(43),
                        "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp_millis()
                    }))
                }
            }
        ))
        .route("/api/integrations/hoot/v1/links/current", axum::routing::get(
            move |headers: HeaderMap| {
                let valid = check_link.load(Ordering::SeqCst);
                let grant = check_grant.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-secret-paws");
                    assert_eq!(headers["x-paws-user-grant"], grant);
                    if valid { (StatusCode::OK, axum::Json(json!({"valid":true}))) }
                    else { (StatusCode::UNAUTHORIZED, axum::Json(json!({}))) }
                }
            }
        ))
        .route("/api/integrations/hoot/v1/links/revoke", axum::routing::post(
            move |headers: HeaderMap| {
                let grant = revokes_grant.clone();
                let calls = revoke_calls.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-secret-paws");
                    assert_eq!(headers["x-paws-user-grant"], grant);
                    calls.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"revoked":true}))
                }
            }
        ))
        .route("/api/integrations/hoot/v1/issues", axum::routing::post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let writes = writes.clone();
                let grant = creates_grant.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-secret-paws");
                    assert_eq!(headers["x-paws-user-grant"], grant);
                    let mut writes = writes.lock().unwrap();
                    writes.push(body);
                    let issue_id = if writes.len() == 1 { ISSUE } else { "6f66e684-fd29-4b17-89b2-e6be5fb24ff2" };
                    axum::Json(json!({
                        "issue_id":issue_id,
                        "identifier":"DEMO-41","status":"delegated","url":"https://linear.app/demo/issue/DEMO-41"
                    }))
                }
            }
        ))
        .route("/api/integrations/hoot/v1/issues/DEMO-41", axum::routing::get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer fixture-secret-paws");
            axum::Json(json!({"identifier":"DEMO-41","status":"verifying","url":"https://linear.app/demo/issue/DEMO-41"}))
        }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    p.app.http = crate::broker::tests::client();
    Arc::get_mut(&mut p.app.setup).unwrap().endpoint = Some(url);
    let tested = p.post("/api/apps/setup/paws/test",json!({"schema_revision":schema,"auth":"paws","fields":{"api_key":"fixture-secret-paws"}})).await?;
    p.post("/api/apps/setup/paws/save",json!({"revision":0,"schema_revision":schema,"auth":"paws","candidate":tested["candidate"]})).await?;
    let paused = p.post("/api/settings/pause", json!({})).await?;
    let plugin = &paused["plugins"][0];
    assert_eq!(plugin["plugin"], "paws");
    p.post("/api/settings/activate",json!({"revision":paused["revision"],"channel":"C1","sources":[],"plugins":[{"id":"paws","revision":plugin["revision"],"connection":plugin["connection"],"access":"write"}]})).await?;
    let policy = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    assert!(policy["available"].to_string().contains("paws_start_work"));

    // Without the mock, the member account request stops at the address check.
    crate::egress::fake_dns::answer("paws.example.test", &["10.0.0.5"]);
    let connection = plugin["connection"].as_i64().unwrap();
    let refused = view.installed["paws"]
        .broker(&p.app, "paws", None)
        .paws_link::<Value>(
            crate::broker::paws::Link::Start,
            connection,
            Some(&json!({})),
            None,
        )
        .await
        .unwrap_err();
    assert!(refused.is::<crate::egress::Refused>(), "{refused:#}");
    assert_eq!(crate::egress::fake_dns::lookups("paws.example.test"), 1);
    let brief = json!({"title":"Improve empty states","description":"Add a UI regression test."});
    let broker = view.installed["paws"]
        .broker(&p.app, "paws", None)
        .scoped(&json!({}));
    let plan = broker.plan("paws", "create", brief.clone()).await?;
    assert_eq!(plan.preview()["body"], brief);
    assert!(!serde_json::to_string(&review["candidate"]["tools"])?.contains("request_id"));
    assert!(starts.lock().unwrap().is_empty());

    p.providers.choices.lock().unwrap().extend([
        batch(&[("paws_start_work", brief.clone())]),
        smart_reply("I sent you a private sign-in link."),
    ]);
    p.ask(
        1,
        "U2",
        "Ask Paws to improve empty states and add a regression test.",
    )
    .await?;
    assert!(starts.lock().unwrap().is_empty());
    let invite = {
        let notices = p.slack.ephemerals.lock().unwrap();
        let entry = notices
            .iter()
            .find(|(_, actor, text)| actor == "U2" && text.contains("Connect your Paws account"))
            .unwrap();
        entry
            .2
            .split_once('<')
            .unwrap()
            .1
            .split_once('|')
            .unwrap()
            .0
            .to_owned()
    };
    assert!(
        !p.slack
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, _, text)| text.contains(&invite))
    );
    let invite_url = url::Url::parse(&invite)?;
    let invite = format!("{}?{}", invite_url.path(), invite_url.query().unwrap());
    async fn browser(
        app: &App,
        path: &str,
        cookie: Option<&str>,
    ) -> Result<axum::response::Response> {
        let mut req = Request::get(path);
        if let Some(cookie) = cookie {
            req = req.header(header::COOKIE, cookie);
        }
        Ok(web::router(app.clone())
            .oneshot(req.body(Body::empty())?)
            .await?)
    }
    assert!(
        browser(&p.app, &invite, None).await?.headers()[header::LOCATION]
            .to_str()?
            .starts_with("/auth/slack?paws_ticket=")
    );
    let foreign = p.headers[header::COOKIE].to_str()?;
    assert_eq!(
        browser(&p.app, &invite, Some(foreign)).await?.status(),
        StatusCode::FORBIDDEN
    );
    let (member, csrf) = auth::fixture_session(&p.app, "U2").await?;
    let connected = browser(&p.app, &invite, Some(&member)).await?;
    assert_eq!(connected.status(), StatusCode::SEE_OTHER);
    assert!(
        connected.headers()[header::LOCATION]
            .to_str()?
            .starts_with("https://paws.example.test/")
    );
    let state = consent.lock().unwrap()["state"]
        .as_str()
        .unwrap()
        .to_owned();
    let callback = format!("/auth/paws/callback?state={state}&code={}", "C".repeat(43));
    let (other_session, _) = auth::fixture_session(&p.app, "U2").await?;
    assert_eq!(
        browser(&p.app, &callback, Some(&other_session))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        browser(&p.app, &callback, Some(&member)).await?.status(),
        StatusCode::OK
    );
    assert_eq!(
        browser(&p.app, &callback, Some(&member)).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert!(starts.lock().unwrap().is_empty());
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT sealed_grant FROM paws_member_grants WHERE actor='U2'")
            .fetch_one(&db)
            .await?;
    assert!(
        !sealed
            .windows(user_grant.len())
            .any(|bytes| bytes == user_grant.as_bytes())
    );

    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(batch(&[("paws_start_work", brief.clone())]));
    let id = p
        .ask(
            2,
            "U2",
            "Ask Paws to improve empty states and add a regression test.",
        )
        .await?;
    assert!(starts.lock().unwrap().is_empty());
    assert!(
        p.slack
            .sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .3
            .contains("Improve empty states")
    );
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Delegated DEMO-41."));
    p.ask(3, "U2", &format!("confirm {id}")).await?;
    let receipt: String = sqlx::query_scalar("SELECT receipt_id FROM plugin_write_receipts WHERE plugin_id='paws' AND status='succeeded'")
        .fetch_one(&db).await?;
    let mut expected = brief;
    let request_id = crate::broker::state_digest(&format!("hoot/paws-create/v1:{receipt}"));
    expected["request_id"] = json!(request_id);
    assert_eq!(*starts.lock().unwrap(), vec![expected]);
    let event = issue_event();
    for _ in 0..2 {
        assert_eq!(
            send_fixture_event(&p.app, &event).await,
            StatusCode::ACCEPTED
        );
    }
    paws_webhooks::drain(&p.app, &notification_config).await?;
    paws_webhooks::drain(&p.app, &notification_config).await?;
    assert_eq!(*p.slack.paws_notices.lock().unwrap(), vec![(
        "U2".into(),
        "Your Paws pull request is ready for review: https://github.com/demo/public-repo/pull/2".into(),
    )]);
    let mut question = event.clone();
    question["id"] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAC");
    question["type"] = json!("question.opened");
    question["data"] = json!({
        "issue_id":ISSUE,"issue_key":"DEMO-2","url":"https://linear.app/issue/DEMO-2",
        "question_id":"question_1"
    });
    for _ in 0..2 {
        assert_eq!(
            send_fixture_event(&p.app, &question).await,
            StatusCode::ACCEPTED
        );
    }
    paws_webhooks::drain(&p.app, &notification_config).await?;
    paws_webhooks::drain(&p.app, &notification_config).await?;
    {
        let notices = p.slack.paws_notices.lock().unwrap();
        assert_eq!(notices.len(), 2);
        assert_eq!(notices[1].0, "U2");
        assert!(notices[1].1.contains("https://linear.app/issue/DEMO-2"));
        assert!(!notices[1].1.contains("question_1"));
    }
    let mut remotely_revoked = event.clone();
    remotely_revoked["id"] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAA");
    live_link.store(false, Ordering::SeqCst);
    assert_eq!(
        send_fixture_event(&p.app, &remotely_revoked).await,
        StatusCode::ACCEPTED
    );
    paws_webhooks::drain(&p.app, &notification_config).await?;
    assert_eq!(p.slack.paws_notices.lock().unwrap().len(), 2);
    live_link.store(true, Ordering::SeqCst);
    p.providers.choices.lock().unwrap().extend([
        batch(&[("paws_issue_status", json!({"identifier":"DEMO-41"}))]),
        smart_reply("DEMO-41 is verifying."),
    ]);
    p.ask(4, "U2", "Check the Paws status of DEMO-41").await?;
    let prompts = serde_json::to_string(&*p.providers.prompts.lock().unwrap())?;
    assert!(
        prompts.contains("verifying") && prompts.contains("https://linear.app/demo/issue/DEMO-41")
    );
    assert!(!prompts.contains("fixture-secret-paws") && !prompts.contains(request_id.as_str()));
    assert!(
        !prompts.contains(&user_grant) && !prompts.contains(&invite) && !prompts.contains(ISSUE)
    );
    let policy = p
        .post("/api/channel/actions", json!({"channel":"C1"}))
        .await?;
    // Delegated work asks every time. An older exception is still accepted
    // and changes nothing, and the outside-content exception cannot name it.
    assert_eq!(policy["always_ask"], json!(["paws/paws_start_work"]));
    dashboard(
        &p.app,
        &p.headers,
        "/api/channel/actions",
        Some(json!({"channel":"C1","version":policy["version"],
            "tools":["paws/paws_start_work"],"after_outside":["paws/paws_start_work"]})),
        StatusCode::CONFLICT,
    )
    .await?;
    p.post(
        "/api/channel/actions",
        json!({"channel":"C1","version":policy["version"],"tools":["paws/paws_start_work"]}),
    )
    .await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "paws_start_work",
            json!({"title":"Improve search hints","description":"Add a regression test."}),
        )]),
        smart_reply("Paws accepted the new issue."),
    ]);
    let id = p.ask(5, "U2", "Ask Paws to improve search hints.").await?;
    assert_eq!(starts.lock().unwrap().len(), 1);
    p.ask(6, "U2", &format!("confirm {id}")).await?;
    assert_eq!(starts.lock().unwrap().len(), 2);
    assert_ne!(starts.lock().unwrap()[1]["request_id"], request_id);
    let unlinked = web::router(p.app.clone())
        .oneshot(
            Request::post("/auth/paws/unlink")
                .header(header::COOKIE, &member)
                .header(header::ORIGIN, &p.app.config.public_url)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("csrf={csrf}")))?,
        )
        .await?;
    assert_eq!(unlinked.status(), StatusCode::OK);
    assert_eq!(revokes.load(Ordering::SeqCst), 1);
    let mut locally_revoked = event;
    locally_revoked["id"] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAB");
    assert_eq!(
        send_fixture_event(&p.app, &locally_revoked).await,
        StatusCode::ACCEPTED
    );
    paws_webhooks::drain(&p.app, &notification_config).await?;
    assert_eq!(p.slack.paws_notices.lock().unwrap().len(), 2);
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "paws_start_work",
            json!({"title":"Fix placeholder","description":"Update the docs."}),
        )]),
        smart_reply("You need to link your Paws account again."),
    ]);
    p.ask(7, "U2", "Ask Paws to fix placeholder documentation.")
        .await?;
    assert_eq!(starts.lock().unwrap().len(), 2);

    // Reviewing a moved destination is not authorization to send it the old
    // instance's token. Disconnect the Paws app before approving that update.
    let staged = p.post("/api/apps/stage", local(&bytes)).await?;
    let unbound = p.post("/api/apps/review", staged).await?;
    let review = p
        .post(
            "/api/apps/review",
            bind(&unbound, "https://other-paws.example.test"),
        )
        .await?;
    dashboard(
        &p.app,
        &p.headers,
        "/api/apps/installs",
        Some(approve(&review)),
        StatusCode::CONFLICT,
    )
    .await?;
    assert_eq!(
        load(&p.app, None).await?.installed["paws"].digest,
        installed_digest
    );
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn generic_destination_installs_queue_with_its_reviewed_origin(db: PgPool) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let p = Pilot::new(db.clone()).await?;

    async fn review_origin(p: &Pilot, archive: &[u8], origin: &str) -> Result<Value> {
        let staged = p
            .post(
                "/api/apps/stage",
                json!({"kind":"local","bytes":STANDARD.encode(archive)}),
            )
            .await?;
        let preview = p.post("/api/apps/review", staged).await?;
        p.post(
            "/api/apps/review",
            json!({"id":preview["id"],"destination":{"origin":origin,"digest":preview["digest"]}}),
        )
        .await
    }

    fn approve(review: &Value) -> Value {
        json!({"action":"approve","id":review["id"],"digest":review["digest"],"approve_capabilities":true})
    }
    let mut package: Value = serde_json::from_slice(include_bytes!("../registry/queue.hoot"))?;
    let access = &mut package["manifest.json"]["access"]["plugins"][0];
    let marker = crate::broker::manifest::DESTINATION_ORIGIN;
    access["destination"] = json!({"label":"Queue service URL"});
    access["origins"] = json!([marker]);
    for op in access["operations"].as_object_mut().unwrap().values_mut() {
        op["origin"] = json!(marker);
    }
    let bytes = serde_json::to_vec(&package)?;
    let draft = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(&bytes)}),
        )
        .await?;
    let review = p.post("/api/apps/review", draft).await?;
    assert_eq!(review["destinationField"]["label"], "Queue service URL");
    let target = "https://tenant.queue.example";
    let bound = p
        .post(
            "/api/apps/review",
            json!({"id":review["id"],"destination":{"origin":target,"digest":review["digest"]}}),
        )
        .await?;
    assert_eq!(bound["candidate"]["access"]["origins"], json!([target]));
    assert!(bound["destinationField"].is_null());
    assert!(!load(&p.app, None).await?.installed.contains_key("queue"));
    p.post("/api/apps/installs", json!({"action":"approve","id":bound["id"],"digest":bound["digest"],"approve_capabilities":true})).await?;
    let snapshot = load(&p.app, None).await?;
    let access = snapshot.installed["queue"].access.get("queue")?;
    assert_eq!(access.operations["items"].origin, target);
    assert_eq!(access.operations["items"].route, "/items");
    assert_eq!(access.operations["alerts"].route, "/alerts");
    let first_revision = snapshot.installed["queue"].revision;
    // The tombstone may still retain a connection. No old authority may
    // follow a newly reviewed destination, even if the archive is unchanged.
    sqlx::query("INSERT INTO plugin_credentials(team_id,plugin_id,connection_id,field_name,revision,key_id,nonce,ciphertext)
        VALUES ('T1','queue','shared','api_key',1,'fixture',decode(repeat('01',24),'hex'),decode(repeat('02',16),'hex')),
               ('T1','queue:settings','shared','private_field',1,'fixture',decode(repeat('01',24),'hex'),decode(repeat('02',16),'hex'))")
        .execute(&db).await?;
    sqlx::query("INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,auth_choice,settings,updated_by)
        VALUES ('T1','queue','shared',1,repeat('a',64),'queue','{}','fixture')")
        .execute(&db).await?;
    sqlx::query("INSERT INTO plugin_grants(team_id,plugin_id,connection_id,revision,key_id,nonce,ciphertext)
        VALUES ('T1','queue','shared',1,'fixture',decode(repeat('01',24),'hex'),decode(repeat('02',16),'hex'))")
        .execute(&db).await?;
    sqlx::query("INSERT INTO plugin_oauth_clients(team_id,generation,plugin_id,connection_id,binding)
        SELECT team_id,generation,'queue','shared',repeat('a',64) FROM workspace WHERE team_id='T1'")
        .execute(&db).await?;
    p.post(
        "/api/apps/installs",
        json!({"action":"remove","plugin":"queue","revision":first_revision}),
    )
    .await?;
    assert!(!load(&p.app, None).await?.installed.contains_key("queue"));

    // A different source can normalize to the exact same effective bytes.
    // It must not inherit the existing approval just because its digest is known.
    let mut alternative = package.clone();
    alternative["manifest.json"]["access"]["plugins"][0]["destination"]["label"] =
        json!("Alternate Queue service URL");
    let altered = serde_json::to_vec(&alternative)?;
    assert_ne!(digest(&bytes), digest(&altered));
    let imposter = review_origin(&p, &altered, target).await?;
    assert_eq!(imposter["digest"], bound["digest"]);
    let conflict = dashboard(
        &p.app,
        &p.headers,
        "/api/apps/installs",
        Some(approve(&imposter)),
        StatusCode::CONFLICT,
    )
    .await?;
    assert!(
        conflict
            .to_string()
            .contains("different archive or publisher"),
        "{conflict}"
    );
    assert!(!load(&p.app, None).await?.installed.contains_key("queue"));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM plugin_credentials WHERE plugin_id='queue' AND team_id='T1'"
        )
        .fetch_one(&db)
        .await?,
        1
    );

    let moved_origin = "https://new-tenant.queue.example";
    let moved = review_origin(&p, &bytes, moved_origin).await?;
    assert_ne!(moved["digest"], bound["digest"]);
    assert_eq!(moved["candidate"]["version"], bound["candidate"]["version"]);
    p.post("/api/apps/installs", approve(&moved)).await?;
    let updated = load(&p.app, None).await?;
    assert_eq!(
        updated.installed["queue"].access.get("queue")?.operations["items"].origin,
        moved_origin
    );
    assert_eq!(updated.installed["queue"].revision, first_revision + 2);
    for query in [
        "SELECT count(*) FROM plugin_credentials WHERE team_id='T1' AND plugin_id IN ('queue','queue:settings')",
        "SELECT count(*) FROM plugin_settings WHERE team_id='T1' AND plugin_id='queue'",
        "SELECT count(*) FROM plugin_grants WHERE team_id='T1' AND plugin_id='queue'",
        "SELECT count(*) FROM plugin_oauth_clients WHERE team_id='T1' AND plugin_id='queue'",
        "SELECT count(*) FROM channel_grants WHERE team_id='T1' AND plugin_id='queue' AND approved",
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(query).fetch_one(&db).await?,
            0,
            "{query}"
        );
    }
    let versions:Vec<(String,String)> = sqlx::query_as(
        "SELECT digest,release_source_digest FROM plugin_versions WHERE team_id='T1' AND plugin_id='queue'",
    ).fetch_all(&db).await?;
    assert_eq!(versions.len(), 2);
    assert!(versions.iter().all(|(_, source)| source == &digest(&bytes)));
    assert!(
        versions
            .iter()
            .any(|(effective, _)| bound["digest"].as_str() == Some(effective.as_str()))
    );
    assert!(
        versions
            .iter()
            .any(|(effective, _)| moved["digest"].as_str() == Some(effective.as_str()))
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn generic_destination_installs_cannot_race_two_release_sources(db: PgPool) -> Result<()> {
    let _p = Pilot::new(db.clone()).await?;
    async fn publish(db: &PgPool, bytes: &[u8]) -> std::result::Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
            VALUES ('T1','release_race',encode(sha256($1),'hex'),$1,'Local archive','1.0.0','archive',true,'{}')")
            .bind(bytes).execute(db).await?;
        Ok(())
    }
    let (left, right) = tokio::join!(
        publish(&db, b"synthetic source one"),
        publish(&db, b"synthetic source two")
    );
    let conflict = match (left, right) {
        (Ok(()), Err(error)) | (Err(error), Ok(())) => error,
        _ => anyhow::bail!("exactly one immutable source must win"),
    };
    assert_eq!(
        conflict
            .as_database_error()
            .and_then(|error| error.constraint()),
        Some("plugin_release_source_immutable")
    );
    let count: i64=sqlx::query_scalar("SELECT count(*) FROM plugin_versions WHERE team_id='T1' AND plugin_id='release_race' AND release='1.0.0'")
        .fetch_one(&db).await?;
    assert_eq!(count, 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn installed_paws_notifications_only_has_no_actions_and_keeps_linear(
    db: PgPool,
) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let p = Pilot::new(db).await?;
    let bytes = std::fs::read("extensions/paws/paws.hoot")?;
    let stage = p
        .post(
            "/api/apps/stage",
            json!({"kind":"local","bytes":STANDARD.encode(bytes)}),
        )
        .await?;
    let unbound = p.post("/api/apps/review", stage).await?;
    let reviewed = p
        .post(
            "/api/apps/review",
            json!({
                "id":unbound["id"],
                "destination":{"origin":"https://paws.example.test","digest":unbound["digest"]}
            }),
        )
        .await?;
    assert_eq!(reviewed["candidate"]["access"]["operations"], json!({}));
    assert_eq!(
        reviewed["candidate"]["access"]["credential"]["kind"],
        "origin_only"
    );
    assert_eq!(reviewed["candidate"]["tools"], json!([]));
    assert_eq!(reviewed["candidate"]["auth"], json!([]));
    p.post("/api/apps/installs", json!({
        "action":"approve","id":reviewed["id"],"digest":reviewed["digest"],"approve_capabilities":true
    })).await?;
    let view = load(&p.app, None).await?;
    assert!(
        view.installed["paws"]
            .access
            .get("paws")?
            .operations
            .is_empty()
    );
    let setup = view.setup.entry("paws").unwrap();
    assert!(setup.auth.is_empty() && setup.actions.is_empty());
    assert!(
        setup
            .notification_setup
            .as_ref()
            .is_some_and(|n| n.origin_operation.is_none())
    );
    assert!(view.setup.entry("linear").is_some());
    let status = dashboard(
        &p.app,
        &p.headers,
        "/api/apps/paws/notifications",
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(status, json!({"state":"available"}));
    Ok(())
}
