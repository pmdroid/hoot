use super::*;
use crate::fixtures;
use axum::{
    body::{Body as HttpBody, to_bytes},
    http::{Request, header},
};
use sqlx::PgPool;
use tower::ServiceExt;

fn config() -> Config {
    Config {
        threads: Default::default(),
        audit_days: crate::config::AUDIT_DAYS,
        limits: Default::default(),
        review_model: None,
        team_id: "T1".into(),
        app_id: "A1".into(),
        bot_user_id: "UHOOT".into(),
        generation: 1,
        transport: crate::config::SlackTransport::Socket(String::new()),
        bot_token: String::new(),
        client_id: String::new(),
        linear_client: None,
        personal_oauth: None,
        github_app: None,
        mcp_reads: Default::default(),
        mcp_status: None,
        plugin_signatures: Default::default(),
        github_client: None,
        client_secret: String::new(),
        public_url: "https://example.org".into(),
        key_id: "demo".into(),
        key: [3; 32].into(),
        older_keys: Default::default(),
        database_url: String::new(),
        bind: "127.0.0.1:3000".parse().unwrap(),
    }
}

#[test]
fn credentials_are_bound_to_connection_and_key_version() {
    let mut cfg = config();
    let seal = || Bundle::seal(&cfg, "sentry", 5, "active", "private-fixture").unwrap();
    let mut b = seal();
    assert_ne!(b.nonce, seal().nonce);
    assert_eq!(b.open(&cfg, "sentry", "active").unwrap(), "private-fixture");
    assert!(b.open(&cfg, "openrouter", "active").is_err());
    assert!(b.open(&cfg, "sentry", "candidate").is_err());
    cfg.team_id.push('2');
    assert!(b.open(&cfg, "sentry", "active").is_err());
    cfg = config();
    cfg.key[0] ^= 1;
    assert!(b.open(&cfg, "sentry", "active").is_err());
    cfg = config();
    cfg.key_id = "new".into();
    assert!(b.open(&cfg, "sentry", "active").is_err());
    b.key_id = "new".into();
    assert!(b.open(&cfg, "sentry", "active").is_err());
    b.key_id = "demo".into();
    cfg = config();
    b.revision += 1;
    assert!(b.open(&cfg, "sentry", "active").is_err());
    b.revision -= 1;
    b.ciphertext[0] ^= 1;
    assert!(b.open(&cfg, "sentry", "active").is_err());
}

#[tokio::test]
async fn candidates_are_ephemeral_session_bound_and_single_use() {
    let vault = Candidates::default();
    let make = |id: Uuid, expires| Candidate {
        session_id: "first".into(),
        generation: 1,
        selection: Selection::Model {
            id: "google/flash".into(),
            tools: true,
        },
        key: Bundle::seal(&config(), "openrouter", 1, &id.to_string(), "key").unwrap(),
        supplied: true,
        expires,
    };
    let id = Uuid::new_v4();
    assert!(vault.insert(id, make(id, Instant::now())).await.is_ok());
    assert!(vault.take(id, "first").await.is_err());
    assert!(
        vault
            .insert(id, make(id, Instant::now() + TEST_TTL))
            .await
            .is_ok()
    );
    assert!(vault.take(id, "second").await.is_err());
    let (a, b) = tokio::join!(vault.take(id, "first"), vault.take(id, "first"));
    assert_ne!(a.is_ok(), b.is_ok());
}

async fn post_json(
    app: &App,
    headers: &HeaderMap,
    endpoint: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::post(format!("/api/settings/{endpoint}"))
        .body(HttpBody::from(body.to_string()))
        .unwrap();
    request.headers_mut().extend(headers.clone());
    request
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    let response = routes()
        .with_state(app.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let data = serde_json::from_slice::<Value>(&bytes).unwrap();
    assert!(!data.to_string().contains("private-fixture"));
    (status, data)
}

async fn start(app: &App, headers: &HeaderMap, revision: i64, key: &str) -> Value {
    let req = json!({"provider":"openrouter","revision":revision,"model":"google/flash","key":key});
    let (status, data) = post_json(app, headers, "test", req).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["tools"], true);
    json!({"test_id":data["test_id"]})
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn credential_rotation_and_concurrent_edits(db: PgPool) {
    let app = fixtures::app(db).await;
    let h = auth::admin_headers(&app).await;
    let revision = workspace(&app).await.unwrap().revision;
    let malformed = json!({"provider":"private-fixture-input","revision":revision});
    assert_eq!(
        post_json(&app, &h, "test", malformed).await.0,
        StatusCode::BAD_REQUEST
    );
    let save = start(&app, &h, revision, "private-fixture1").await;
    let mut tampered = save.clone();
    tampered["key"] = json!("private-fixture-override");
    assert_eq!(
        post_json(&app, &h, "save", tampered).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(secret(&app, "openrouter").await.is_err());
    let (status, first) = post_json(&app, &h, "save", save.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["active"], false);
    assert_eq!(first["revision"], revision + 1);
    assert_eq!(
        post_json(&app, &h, "save", save).await.0,
        StatusCode::CONFLICT
    );
    check(&app).await.unwrap();

    let bad =
        json!({"provider":"openrouter","model":"google/flash","revision":revision+1,"key":"bad"});
    assert_eq!(
        post_json(&app, &h, "test", bad).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        secret(&app, "openrouter").await.unwrap(),
        "private-fixture1"
    );

    let save = start(&app, &h, revision + 1, "private-fixture2").await;
    let source = json!({"provider":"sentry","revision":revision+1,"org":"northstar","project":"checkout","environment":"production","key":"private-fixture3"});
    let (status, test) = post_json(&app, &h, "test", source).await;
    assert_eq!(status, StatusCode::OK, "{test}");
    let second = json!({"test_id":test["test_id"]});
    let ((a, _), (b, _)) = tokio::join!(
        post_json(&app, &h, "save", save),
        post_json(&app, &h, "save", second)
    );
    assert!(matches!(
        (a, b),
        (StatusCode::OK, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::OK)
    ));
    let current = workspace(&app).await.unwrap();
    assert_eq!(current.revision, revision + 2);
    assert_eq!(
        secret(&app, "openrouter").await.unwrap(),
        if a == StatusCode::OK {
            "private-fixture2"
        } else {
            "private-fixture1"
        }
    );
    assert_eq!(secret(&app, "sentry").await.is_ok(), b == StatusCode::OK);
    let next = start(&app, &h, current.revision, "private-fixture4").await;
    assert_eq!(post_json(&app, &h, "save", next).await.0, StatusCode::OK);
    assert_eq!(
        secret(&app, "openrouter").await.unwrap(),
        "private-fixture4"
    );

    let cipher: Vec<u8> = sqlx::query_scalar(
        "SELECT ciphertext FROM connection_credentials WHERE provider='openrouter'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(
        !cipher
            .windows(b"private-fixture".len())
            .any(|win| win == b"private-fixture")
    );
    sqlx::query(
        "UPDATE connection_credentials SET revision=revision-1 WHERE provider='openrouter'",
    )
    .execute(&app.db)
    .await
    .unwrap();
    assert!(check(&app).await.is_err());
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn pause_invalidates_old_tests_and_blocks_stale_activation(db: PgPool) {
    let app = fixtures::app(db).await;
    let h = auth::admin_headers(&app).await;
    let revision = workspace(&app).await.unwrap().revision;
    let save = start(&app, &h, revision, "private-fixture1").await;
    let (status, paused) = post_json(&app, &h, "pause", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paused["revision"], revision + 1);
    assert_eq!(
        post_json(&app, &h, "save", save).await.0,
        StatusCode::CONFLICT
    );
    assert!(secret(&app, "openrouter").await.is_err());
    let old = json!({"revision":revision,"channel":"C1"});
    assert_eq!(
        post_json(&app, &h, "activate", old).await.0,
        StatusCode::CONFLICT
    );
    let fresh = json!({"revision":revision+1,"channel":"C1"});
    assert_eq!(
        post_json(&app, &h, "activate", fresh).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(!workspace(&app).await.unwrap().active);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn changing_channel_defaults_preserves_existing_channels(db: PgPool) {
    let app = fixtures::app(db).await;
    let h = auth::admin_headers(&app).await;
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,lock_mode)
        SELECT team_id,generation,'C1','existing',true,scope_revision,'threads',false FROM workspace")
        .execute(&app.db).await.unwrap();
    let before = workspace(&app).await.unwrap();
    let change = json!({"revision":before.revision,"mode":"smart_sleeping","mode_locked":true});
    let (status, settings) = post_json(&app, &h, "channel-defaults", change.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["revision"], before.revision + 1);
    assert_eq!(settings["channel_defaults"]["mode"], "smart_sleeping");
    assert_eq!(settings["channel_defaults"]["mode_locked"], true);
    let after = workspace(&app).await.unwrap();
    assert_eq!(after.reply_mode, before.reply_mode);
    let existing: (String, bool) =
        sqlx::query_as("SELECT reply_mode,lock_mode FROM channel_settings WHERE channel='C1'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(existing, ("threads".into(), false));
    assert_eq!(
        post_json(&app, &h, "channel-defaults", change).await.0,
        StatusCode::CONFLICT
    );
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn model_switch_keeps_scope_but_rotation_invalidates_queued_work(db: PgPool) {
    let app = fixtures::app(db).await;
    let h = auth::admin_headers(&app).await;
    let revision = workspace(&app).await.unwrap().revision;
    let first = start(&app, &h, revision, "private-fixture-key").await;
    let (status, _) = post_json(&app, &h, "save", first).await;
    assert_eq!(status, StatusCode::OK);

    let source = json!({"provider":"sentry","revision":revision+1,"org":"northstar",
        "project":"checkout","environment":"production","key":"private-fixture-token"});
    let (status, proof) = post_json(&app, &h, "test", source).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_json(&app, &h, "save", json!({"test_id":proof["test_id"]})).await;
    assert_eq!(status, StatusCode::OK);
    let w = workspace(&app).await.unwrap();
    assert!(run_secret(&app, "sentry", w.scope_revision).await.is_err());

    let bad_channel = json!({"channel":"C2", "revision": w.revision});
    assert_eq!(
        post_json(&app, &h, "activate", bad_channel).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, defaults) = post_json(
        &app,
        &h,
        "channel-defaults",
        json!({"revision":w.revision,"mode":"smart_sleeping","mode_locked":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let valid = json!({"channel":"C1","revision":defaults["revision"]});
    let (status, _) = post_json(&app, &h, "activate", valid).await;
    assert_eq!(status, StatusCode::OK);
    let new_channel: (String, bool) =
        sqlx::query_as("SELECT reply_mode,lock_mode FROM channel_settings WHERE channel='C1'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(new_channel, ("smart_sleeping".into(), true));
    let active = workspace(&app).await.unwrap();
    assert!(active.active);
    assert_eq!(
        *run_secret(&app, "sentry", active.scope_revision)
            .await
            .unwrap(),
        "private-fixture-token"
    );

    let model = json!({"provider":"openrouter","revision":active.revision,"model":"other/chat"});
    let (status, proof) = post_json(&app, &h, "test", model).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(proof["tools"], false);
    let (status, _) = post_json(&app, &h, "save", json!({"test_id":proof["test_id"]})).await;
    assert_eq!(status, StatusCode::OK);
    let changed = workspace(&app).await.unwrap();
    assert!(changed.active);
    assert_eq!(active.scope_revision, changed.scope_revision);
    assert!(changed.model_revision > active.model_revision);
    assert_eq!(
        *run_secret(&app, "openrouter", active.scope_revision)
            .await
            .unwrap(),
        "private-fixture-key"
    );

    let rotated = start(&app, &h, changed.revision, "private-fixture-new").await;
    let (status, _) = post_json(&app, &h, "save", rotated).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        run_secret(&app, "openrouter", active.scope_revision)
            .await
            .is_err()
    );
    assert_eq!(
        secret(&app, "openrouter").await.unwrap(),
        "private-fixture-new"
    );
    assert!(!workspace(&app).await.unwrap().active);

    // A valid ciphertext copied from another row cannot be opened here.
    sqlx::query(
        "UPDATE connection_credentials c SET nonce=s.nonce,ciphertext=s.ciphertext
        FROM connection_credentials s WHERE c.provider='openrouter' AND s.provider='sentry'",
    )
    .execute(&app.db)
    .await
    .unwrap();
    assert!(secret(&app, "openrouter").await.is_err());
    assert!(check(&app).await.is_err());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn datadog_upgrade_pauses_only_the_expanded_scope(db: sqlx::PgPool) -> anyhow::Result<()> {
    for migration in crate::MIGRATIONS.iter().filter(|m| m.version < 9) {
        sqlx::raw_sql(migration.sql.clone()).execute(&db).await?;
    }
    sqlx::query("INSERT INTO workspace(team_id,generation,active,datadog_monitor,datadog_key_revision) VALUES('T1',1,true,'datadoghq.eu/42/api/prod',4),('T2',1,true,'',0)").execute(&db).await?;
    sqlx::raw_sql(include_str!("../../migrations/0009_app_connections.sql"))
        .execute(&db)
        .await?;
    let rows:Vec<(bool,String,i64,i64)>=sqlx::query_as("SELECT active,datadog_site,scope_revision,datadog_key_revision FROM workspace ORDER BY team_id").fetch_all(&db).await?;
    assert_eq!(
        rows,
        [
            (false, "datadoghq.eu".into(), 1, 4),
            (true, "".into(), 0, 0)
        ]
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn discovery_upgrade_invalidates_old_linear_scope(db: sqlx::PgPool) -> anyhow::Result<()> {
    for migration in crate::MIGRATIONS.iter().filter(|m| m.version < 10) {
        sqlx::raw_sql(migration.sql.clone()).execute(&db).await?;
    }
    sqlx::query("INSERT INTO workspace(team_id,generation,active,linear_project,linear_key_revision,linear_oauth) VALUES('T1',1,true,'old',4,true),('T2',1,true,'',0,false)").execute(&db).await?;
    sqlx::raw_sql(include_str!("../../migrations/0010_linear_discovery.sql"))
        .execute(&db)
        .await?;
    let rows:Vec<(bool,String,i64,i64,bool)>=sqlx::query_as("SELECT active,linear_scope,scope_revision,linear_key_revision,linear_oauth FROM workspace ORDER BY team_id").fetch_all(&db).await?;
    assert_eq!(
        rows,
        [
            (false, "workspace".into(), 1, 4, true),
            (true, "".into(), 0, 0, false)
        ]
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn mentions_default_preserves_installed_channel_modes(db: PgPool) -> anyhow::Result<()> {
    for migration in crate::MIGRATIONS.iter().filter(|m| m.version < 13) {
        sqlx::raw_sql(migration.sql.clone()).execute(&db).await?;
    }
    sqlx::query(
        "INSERT INTO workspace(team_id,generation,reply_mode) VALUES
        ('T1',1,'mentions'),('T2',1,'threads'),('T3',1,'all')",
    )
    .execute(&db)
    .await?;
    sqlx::raw_sql(include_str!("../../migrations/0013_smart_mode.sql"))
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO workspace(team_id,generation) VALUES ('T4',1)")
        .execute(&db)
        .await?;
    let modes: Vec<String> =
        sqlx::query_scalar("SELECT reply_mode FROM workspace ORDER BY team_id")
            .fetch_all(&db)
            .await?;
    assert_eq!(modes, ["mentions", "threads", "all", "mentions"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn sentry_discovery_proves_only_a_verified_target(db: PgPool) {
    let app = fixtures::app(db).await;
    let h = auth::admin_headers(&app).await;
    let revision = workspace(&app).await.unwrap().revision;
    let mut req = json!({"provider":"sentry","revision":revision,"key":"multiple"});
    let (status, choices) = post_json(&app, &h, "test", req.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        choices,
        json!({"choose":"project","scope":{"org":"northstar"},"options":["billing","checkout"]})
    );
    assert!(secret(&app, "sentry").await.is_err());
    req["org"] = json!("northstar");
    req["project"] = json!("checkout");
    let (status, proof) = post_json(&app, &h, "test", req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        proof["source"],
        json!({"org":"northstar","project":"checkout","environment":"production"})
    );
    for key in ["bad", "empty"] {
        let (status, data) = post_json(
            &app,
            &h,
            "test",
            json!({"provider":"sentry","revision":revision,"key":key}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(data.get("test_id").is_none());
    }
    let (status, saved) = post_json(&app, &h, "save", json!({"test_id":proof["test_id"]})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["sentry"], proof["source"]);
    let (_, again) = post_json(
        &app,
        &h,
        "test",
        json!({"provider":"sentry","revision":saved["revision"]}),
    )
    .await;
    assert_eq!(again, choices);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_upgrade_preserves_approvals_and_existing_scope(db: PgPool) -> anyhow::Result<()> {
    for migration in crate::MIGRATIONS.iter().filter(|m| m.version < 14) {
        sqlx::raw_sql(migration.sql.clone()).execute(&db).await?;
    }
    sqlx::query("INSERT INTO workspace(team_id,generation,channel,active,reply_mode,scope_revision,pending_sources) VALUES
        ('T1',2,'C1',true,'smart',8,'{github}'),('T2',1,'C2',false,'threads',22,'{}'),('T3',1,'',false,'mentions',0,'{}')")
        .execute(&db).await?;
    sqlx::raw_sql(include_str!("../../migrations/0014_channels.sql"))
        .execute(&db)
        .await?;
    let channels =
        sqlx::query_as::<_, Workspace>("SELECT * FROM channel_workspace ORDER BY team_id")
            .fetch_all(&db)
            .await?;
    assert_eq!(channels.len(), 2);
    assert!(channels[0].active && channels[0].channel == "C1");
    assert_eq!(channels[0].pending_sources, ["github"]);
    assert_eq!(channels[0].scope_revision, 8);
    assert_eq!(channels[0].reply_mode, "smart");
    assert!(!channels[1].active && channels[1].reply_mode == "threads");
    Ok(())
}

async fn get_apps(app: &App, headers: &HeaderMap) -> (StatusCode, Value) {
    let mut request = Request::get("/api/apps").body(HttpBody::empty()).unwrap();
    request.headers_mut().extend(headers.clone());
    let response = routes()
        .with_state(app.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn bundled_apps_manifest_is_a_supported_version() {
    assert_eq!(apps::MANIFEST["version"], apps::MANIFEST_VERSION);
    let plugins = apps::MANIFEST["plugins"].as_array().unwrap();
    // Every entry is discovered from plugins/<id>/setup.ts and carries its
    // content revision, which option reads and saves must echo.
    for plugin in plugins {
        assert!(plugin["id"].is_string() && plugin["revision"].is_string());
    }
}

#[tokio::test]
async fn apps_metadata_needs_a_dashboard_session() {
    let db = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://hoot@127.0.0.1:1/unused")
        .unwrap();
    let app = App::new(db, config()).unwrap();
    let (status, data) = get_apps(&app, &HeaderMap::new()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(data.get("manifest").is_none());
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn apps_metadata_is_served_to_admins_only(db: PgPool) {
    let app = fixtures::app(db).await;
    let member = auth::test_headers(&app, "U2").await;
    assert_eq!(get_apps(&app, &member).await.0, StatusCode::FORBIDDEN);
    let admin = auth::admin_headers(&app).await;
    let (status, data) = get_apps(&app, &admin).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["manifest"], *apps::MANIFEST);
    assert_eq!(data["connections"], json!({}));
}
