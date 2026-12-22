use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use rsa::{
    PrivateKey,
    pkcs1::{EncodeRsaPrivateKey, LineEnding},
};

const PATH: &str = "/api/settings/credentials";

fn form<'a>(settings: &'a Value, id: &str) -> &'a str {
    settings["credential_forms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap()["source"]
        .as_str()
        .unwrap()
}

async fn save(p: &Pilot, id: &str, fields: Value) -> Result<Value> {
    let w = workspace(&p.app).await?;
    let saved = p
        .post(PATH, json!({"revision":w.revision,"id":id,"fields":fields}))
        .await?;
    assert!(saved["revision"].as_i64().unwrap() > w.revision);
    assert!(!saved.to_string().contains("test-secret"));
    assert!(!saved.to_string().contains("PRIVATE KEY"));
    let current = workspace(&p.app).await?;
    assert_eq!(current.active, w.active);
    assert_eq!(current.scope_revision, w.scope_revision);
    assert_eq!(current.pending_sources, w.pending_sources);
    Ok(saved)
}

async fn reject(p: &Pilot, revision: i64, id: &str, fields: Value) -> Result<StatusCode> {
    let before = workspace(&p.app).await?.revision;
    let mut req = Request::post(PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"revision":revision,"id":id,"fields":fields}).to_string(),
        ))?;
    req.headers_mut().extend(p.headers.clone());
    let res = web::router(p.app.clone()).oneshot(req).await?;
    let status = res.status();
    assert!(status.is_client_error(), "{status}");
    let bytes = to_bytes(res.into_body(), 64 * 1024).await?;
    assert!(!String::from_utf8_lossy(&bytes).contains("fixture-secret"));
    assert_eq!(workspace(&p.app).await?.revision, before);
    Ok(status)
}

pub(super) async fn connect(
    p: &Pilot,
    provider: &str,
    mut params: Value,
    auth: &str,
) -> Result<url::Url> {
    params["revision"] = json!(workspace(&p.app).await?.revision);
    let start = p
        .post(&format!("/api/{provider}/authorize"), params)
        .await?;
    let url = url::Url::parse(start["url"].as_str().unwrap())?;
    assert!(!url.as_str().contains("test-secret"));
    let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
    let res = web::router(p.app.clone())
        .oneshot(
            Request::get(format!("/auth/{provider}/callback?{auth}&state={state}"))
                .header(header::COOKIE, &p.headers[header::COOKIE])
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(
        res.headers()[header::LOCATION],
        format!("/?{provider}=connected")
    );
    Ok(url)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn database_oauth_clients_authorize_without_environment(db: PgPool) -> Result<()> {
    let mut p = Pilot::start(db, false).await?;
    let config = Arc::get_mut(&mut p.app.config).unwrap();
    config.github_client = None;
    let fields = json!({"client_id":"test-client","client_secret":"test-secret"});
    for (id, provider, args) in [("github_oauth", "github", json!({"owner":"acme"}))] {
        let saved = save(&p, id, fields.clone()).await?;
        assert_eq!(form(&saved, id), "database");
        assert_eq!(saved[format!("{provider}_oauth_available")], true);
        let url = connect(&p, provider, args, "code=good").await?;
        assert!(
            url.query_pairs()
                .any(|(k, v)| k == "client_id" && v == "test-client")
        );
        p.approve(provider).await?;
        let approved = workspace(&p.app).await?;
        let other = json!({"client_id":"different-client","client_secret":"fixture-secret-new"});
        reject(&p, approved.revision, id, other).await?;
        reject(&p, approved.revision, id, json!({})).await?;
        assert_eq!(
            settings::run_secret(&p.app, provider, approved.scope_revision)
                .await?
                .as_str(),
            "Bearer original"
        );
    }
    settings::check(&p.app).await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn credential_changes_require_csrf_and_current_revision(db: PgPool) -> Result<()> {
    let mut p = Pilot::start(db, false).await?;
    let revision = workspace(&p.app).await?.revision;
    let fields = json!({"client_id":"test-client","client_secret":"fixture-secret-replacement"});
    let csrf = p.headers.remove("x-csrf-token").unwrap();
    assert_eq!(
        reject(&p, revision, "github_oauth", fields.clone()).await?,
        StatusCode::FORBIDDEN
    );
    p.headers.insert("x-csrf-token", csrf);
    let saved = save(&p, "github_oauth", fields).await?;
    assert_eq!(form(&saved, "github_oauth"), "database");
    assert_eq!(
        reject(&p, revision, "github_oauth", json!({})).await?,
        StatusCode::CONFLICT
    );
    let deleted = save(&p, "github_oauth", json!({})).await?;
    assert_eq!(form(&deleted, "github_oauth"), "environment");
    assert_eq!(deleted["github_oauth_available"], true);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn encrypted_pem_upload_supports_installation_and_blocks_identity_swap(
    db: PgPool,
) -> Result<()> {
    let mut p = Pilot::start(db, false).await?;
    Arc::get_mut(&mut p.app.config).unwrap().github_client = None;
    let revision = workspace(&p.app).await?.revision;
    let fields =
        |key: &str| json!({"app_id":"123","slug":"hoot-team","owner":"acme","private_key":key});
    for invalid in [
        "not base64!".into(),
        STANDARD.encode("fixture-secret-not-a-key"),
        STANDARD.encode(vec![0; 8193]),
    ] {
        reject(&p, revision, "github_app", fields(&invalid)).await?;
    }
    let pem = PrivateKey::new(&mut rand10::rng(), 2048)?.to_pkcs1_pem(LineEnding::LF)?;
    let encoded = STANDARD.encode(pem.as_bytes());
    let saved = save(&p, "github_app", fields(&encoded)).await?;
    assert_eq!(form(&saved, "github_app"), "database");
    assert!(!saved.to_string().contains(&encoded));
    let url = connect(
        &p,
        "github",
        json!({}),
        "installation_id=7&setup_action=install",
    )
    .await?;
    assert_eq!(url.path(), "/apps/hoot-team/installations/new");
    let pending = workspace(&p.app).await?;
    assert!(
        settings::run_secret(&p.app, "github", pending.scope_revision)
            .await
            .is_err()
    );
    p.share("github").await?;
    save(&p, "github_app", fields(&encoded)).await?;
    let approved = workspace(&p.app).await?;
    let mut other = fields(&encoded);
    other["owner"] = json!("another-owner");
    reject(&p, approved.revision, "github_app", other).await?;
    settings::check(&p.app).await?;
    assert!(
        settings::run_secret(&p.app, "github", approved.scope_revision)
            .await?
            .starts_with("app:123:7:")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn adopting_existing_clients_keeps_encrypted_grants_and_channel_approval(
    db: PgPool,
) -> Result<()> {
    let mut p = Pilot::start(db, false).await?;
    connect(&p, "github", json!({"owner":"acme"}), "code=good").await?;
    p.share("github").await?;
    let scope = workspace(&p.app).await?.scope_revision;
    let grants = || {
        sqlx::query_as::<_, (String, i64, Vec<u8>)>(
            "SELECT provider,revision,ciphertext FROM connection_credentials
         WHERE provider='github' ORDER BY provider",
        )
        .fetch_all(&p.app.db)
    };
    let original = grants().await?;
    assert_eq!(original.len(), 1);
    for id in ["github_oauth"] {
        let saved = save(
            &p,
            id,
            json!({"client_id":"test-client","client_secret":"fixture-secret-rotated"}),
        )
        .await?;
        assert_eq!(form(&saved, id), "database");
    }
    assert_eq!(grants().await?, original);
    let config = Arc::get_mut(&mut p.app.config).unwrap();
    config.github_client = None;
    initialize(&p.app).await?;
    settings::check(&p.app).await?;
    assert_eq!(
        settings::run_secret(&p.app, "github", scope)
            .await?
            .as_str(),
        "Bearer original"
    );
    assert_eq!(*p.providers.grants.lock().unwrap(), ["github"]);
    Ok(())
}
