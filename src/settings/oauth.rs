//! Shared GitHub and Linear OAuth grants. Slack remains the dashboard identity.
use super::*;
use axum::{extract::Query, response::Redirect};
use chrono::Utc;
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    revision: i64,
    writes: bool,
}
#[derive(Deserialize)]
pub(super) struct Callback {
    state: Option<String>,
    code: Option<String>,
    installation_id: Option<u64>,
    setup_action: Option<String>,
}

fn redirect_uri(app: &App) -> String {
    format!("{}/auth/linear/callback", app.config.public_url)
}

pub(super) async fn start(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Start>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let (client, _) = app
        .config
        .linear_client
        .as_ref()
        .ok_or_else(|| ApiError::bad("Linear OAuth is disabled."))?;
    let state = Uuid::new_v4().to_string();
    let pending = json!({"state":state,"writes":req.writes,"revision":req.revision,"expires":Utc::now().timestamp()+600});
    let saved=sqlx::query("UPDATE dashboard_session s SET linear_authorization=$1 FROM workspace w WHERE s.id=$2 AND s.team_id=w.team_id AND s.generation=w.generation AND w.revision=$3")
 .bind(pending).bind(session.id).bind(req.revision).execute(&app.db).await?;
    if saved.rows_affected() != 1 {
        return Err(stale());
    }
    let mut url = Url::parse("https://linear.app/oauth/authorize").expect("fixed Linear URL");
    url.query_pairs_mut()
        .append_pair("client_id", client)
        .append_pair("redirect_uri", &redirect_uri(&app))
        .append_pair("response_type", "code")
        .append_pair("actor", "app")
        .append_pair("scope", if req.writes { "read,write" } else { "read" })
        .append_pair("state", &state);
    Ok(Json(json!({"url":url.as_str()})))
}

pub(super) async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Redirect {
    if finish(&app, &headers, q).await.is_ok() {
        Redirect::to("/?linear=connected")
    } else {
        Redirect::to("/?linear=failed")
    }
}

async fn finish(app: &App, headers: &HeaderMap, q: Callback) -> Result<(), ApiError> {
    let session = auth::require(app, headers, false).await?;
    // Consume before exchanging the code. A second callback cannot modify settings.
    let pending:Value=sqlx::query_scalar("WITH pending AS (SELECT id,linear_authorization AS data FROM dashboard_session
 WHERE id=$1 AND linear_authorization->>'state'=$2 AND (linear_authorization->>'expires')::bigint>extract(epoch from now()) FOR UPDATE)
 UPDATE dashboard_session s SET linear_authorization=NULL FROM pending WHERE s.id=pending.id RETURNING pending.data")
 .bind(&session.id).bind(q.state).fetch_optional(&app.db).await?.ok_or_else(stale)?;
    let w = workspace(app).await?;
    if pending["revision"] != w.revision {
        return Err(stale());
    }

    let code = q
        .code
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or_else(stale)?;
    let token = exchange(app, Grant::Code(&code), pending["writes"] == true).await?;
    let id = Uuid::new_v4();
    let candidate = Candidate {
        session_id: session.id,
        generation: w.generation,
        selection: Selection::App(Target::Linear(crate::providers::linear::WORKSPACE.into())),
        key: Bundle::seal(
            &app.config,
            "linear",
            w.revision,
            &id.to_string(),
            &token.encode()?,
        )?,
        expires: Instant::now() + TEST_TTL,
        supplied: true,
    };
    let _ = persist(app, headers, id, candidate).await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(super) struct Token {
    access: String,
    refresh: String,
    expires: i64,
    pub(super) writes: bool,
}
impl Drop for Token {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access.zeroize();
        self.refresh.zeroize();
    }
}
impl Token {
    fn encode(&self) -> anyhow::Result<Zeroizing<String>> {
        let mut result = Zeroizing::new("oauth:".to_owned());
        result.push_str(&Zeroizing::new(serde_json::to_string(self)?));
        Ok(result)
    }
    pub(super) fn header(&self) -> String {
        format!("Bearer {}", self.access)
    }
    fn parse(data: &Value, writes: bool) -> anyhow::Result<Self> {
        let get = |name: &str| {
            data[name]
                .as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
                .map(str::to_owned)
                .context("missing token")
        };
        let ttl = data["expires_in"]
            .as_i64()
            .filter(|n| *n > 120)
            .context("invalid expiry")?;
        let expires = Utc::now()
            .timestamp()
            .checked_add(ttl)
            .context("invalid expiry")?;
        Ok(Self {
            access: get("access_token")?,
            refresh: get("refresh_token")?,
            expires,
            writes,
        })
    }
}
pub(super) fn decode(raw: &str) -> anyhow::Result<Token> {
    Ok(serde_json::from_str(
        raw.strip_prefix("oauth:")
            .context("missing OAuth credential")?,
    )?)
}

enum Grant<'a> {
    Code(&'a str),
    Refresh(&'a str),
}
async fn exchange(app: &App, grant: Grant<'_>, writes: bool) -> anyhow::Result<Token> {
    let (client, secret) = app
        .config
        .linear_client
        .as_ref()
        .context("Linear OAuth unavailable")?;
    let uri = redirect_uri(app);
    let mut form = vec![
        ("client_id", client.as_str()),
        ("client_secret", secret.as_str()),
    ];
    match grant {
        Grant::Code(code) => form.extend([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &uri),
        ]),
        Grant::Refresh(refresh) => {
            form.extend([("grant_type", "refresh_token"), ("refresh_token", refresh)])
        }
    }
    let data = app.providers.linear_token(&form).await?;
    Token::parse(&data, writes)
}

pub(super) async fn authorization(
    app: &App,
    provider: &str,
    revision: i64,
    raw: &str,
) -> anyhow::Result<String> {
    let token = decode(raw)?;
    if token.expires > Utc::now().timestamp() + 120 {
        return Ok(token.header());
    }
    // Refresh tokens rotate. Serialize only near expiry and reread after locking
    // so a concurrent worker can use the already refreshed pair.
    let mut tx = app.db.begin().await?;
    let bundle=sqlx::query_as::<_,Bundle>("SELECT revision,key_id,nonce,ciphertext FROM connection_credentials WHERE provider=$3 AND team_id=$1 AND revision=$2 FOR UPDATE")
 .bind(&app.config.team_id).bind(revision).bind(provider).fetch_one(&mut *tx).await?;
    let current = decode(&Zeroizing::new(bundle.open(
        &app.config,
        provider,
        "active",
    )?))?;
    if current.expires > Utc::now().timestamp() + 120 {
        return Ok(current.header());
    }
    let next = if provider == "github" {
        github_exchange(
            app,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &current.refresh),
            ],
        )
        .await?
    } else {
        exchange(app, Grant::Refresh(&current.refresh), current.writes).await?
    };
    let sealed = Bundle::seal(&app.config, provider, revision, "active", &next.encode()?)?;
    sqlx::query("UPDATE connection_credentials SET key_id=$1,nonce=$2,ciphertext=$3 WHERE team_id=$4 AND provider=$6 AND revision=$5")
 .bind(sealed.key_id).bind(sealed.nonce).bind(sealed.ciphertext).bind(&app.config.team_id).bind(revision).bind(provider).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(next.header())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture values intentionally use the pre-plugin wire format, not Token::encode.
    // A change to the serializer must not silently change these upgrade cases.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn saved_grants_survive_restart_and_refresh_only_in_approved_channels(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        use crate::fixtures::{FakeProviders, app};
        use std::sync::Arc;

        let old = app(db.clone()).await;
        let linear = r#"oauth:{"access":"old","refresh":"refresh1","expires":0,"writes":true}"#;
        let gh = r#"oauth:{"access":"old","refresh":"gh-refresh","expires":0,"writes":false}"#;
        for (provider, raw) in [("linear", linear), ("github", gh)] {
            let sealed = Bundle::seal(&old.config, provider, 1, "active", raw)?;
            sqlx::query(
                "INSERT INTO connection_credentials
                 (team_id,provider,revision,key_id,nonce,ciphertext)
                 VALUES ('T1',$1,1,$2,$3,$4)",
            )
            .bind(provider)
            .bind(sealed.key_id)
            .bind(sealed.nonce)
            .bind(sealed.ciphertext)
            .execute(&db)
            .await?;
        }
        sqlx::query(
            "UPDATE workspace SET active=true, channel='C2', scope_revision=2,
             pending_sources=ARRAY['linear'], github_owner='acme', github_key_revision=1,
             linear_key_revision=1, linear_oauth=true, linear_writes=true,
             linear_scope='workspace'",
        )
        .execute(&db)
        .await?;
        sqlx::query(
            "INSERT INTO channel_settings
             (team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
             VALUES ('T1',1,'C1','engineering',true,1,'mentions',ARRAY['github']),
                    ('T1',1,'C2','ops',true,2,'mentions',ARRAY['linear'])",
        )
        .execute(&db)
        .await?;
        drop(old);

        let fake = Arc::new(FakeProviders::default());
        for _ in 0..2 {
            let mut host = app(db.clone()).await;
            host.providers = fake.clone();
            check(&host).await?;
            let before = fake.grants.lock().unwrap().len();
            assert!(run_secret(&host, "linear", 2).await.is_err());
            assert!(run_secret(&host, "github", 1).await.is_err());
            assert_eq!(fake.grants.lock().unwrap().len(), before);

            for (provider, scope) in [("linear", 1), ("github", 2)] {
                let header = run_secret(&host, provider, scope).await?;
                assert_eq!(header.as_str(), "Bearer rotated");
                let sealed = stored_bundle(&host, provider, Some(scope)).await?;
                let token = decode(&sealed.open(&host.config, provider, "active")?)?;
                assert_eq!(token.writes, provider == "linear");
            }
        }
        let grants = fake.grants.lock().unwrap();
        assert_eq!(*grants, ["refresh_token", "github-refresh"]);
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn saved_linear_api_keys_do_not_trigger_oauth(db: sqlx::PgPool) -> anyhow::Result<()> {
        let mut app = crate::fixtures::app(db).await;
        let fake = std::sync::Arc::new(crate::fixtures::FakeProviders::default());
        app.providers = fake.clone();
        let pair = "fixture-secret-reader:fixture-secret-writer";
        let sealed = Bundle::seal(&app.config, "linear", 1, "active", pair)?;
        sqlx::query(
            "INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext)
             VALUES ('T1','linear',1,$1,$2,$3)",
        )
        .bind(sealed.key_id)
        .bind(sealed.nonce)
        .bind(sealed.ciphertext)
        .execute(&app.db)
        .await?;
        sqlx::query(
            "UPDATE workspace SET linear_scope='workspace', linear_key_revision=1,
             linear_oauth=false, linear_writes=true",
        )
        .execute(&app.db)
        .await?;
        check(&app).await?;
        assert_eq!(secret(&app, "linear").await?, pair);
        assert!(fake.grants.lock().unwrap().is_empty());
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn github_refresh_is_serialized_and_stored_encrypted(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let mut app = crate::fixtures::app(db).await;
        let fake = std::sync::Arc::new(crate::fixtures::FakeProviders::default());
        app.providers = fake.clone();
        let token = Token {
            access: "expired".into(),
            refresh: "gh-refresh".into(),
            expires: 0,
            writes: false,
        };
        let sealed = Bundle::seal(&app.config, "github", 1, "active", &token.encode()?)?;
        sqlx::query("INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext) VALUES('T1','github',1,$1,$2,$3)").bind(sealed.key_id).bind(sealed.nonce).bind(sealed.ciphertext).execute(&app.db).await?;
        sqlx::query("UPDATE workspace SET github_owner='acme',github_key_revision=1")
            .execute(&app.db)
            .await?;
        let (a, b) = tokio::try_join!(secret(&app, "github"), secret(&app, "github"))?;
        assert_eq!(a, "Bearer rotated");
        assert_eq!(a, b);
        let raw =
            stored_bundle(&app, "github", None)
                .await?
                .open(&app.config, "github", "active")?;
        assert_eq!(decode(&raw)?.refresh, "next");
        assert_eq!(*fake.grants.lock().unwrap(), ["github-refresh"]);
        Ok(())
    }
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn concurrent_refresh_rotates_the_encrypted_pair_once(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let mut app = crate::fixtures::app(db).await;
        let fake = std::sync::Arc::new(crate::fixtures::FakeProviders::default());
        app.providers = fake.clone();
        let token = Token {
            access: "expired".into(),
            refresh: "refresh1".into(),
            expires: 0,
            writes: false,
        };
        let sealed = Bundle::seal(&app.config, "linear", 1, "active", &token.encode()?)?;
        sqlx::query("INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext) VALUES('T1','linear',1,$1,$2,$3)").bind(sealed.key_id).bind(sealed.nonce).bind(sealed.ciphertext).execute(&app.db).await?;
        sqlx::query("UPDATE workspace SET linear_key_revision=1,linear_oauth=true")
            .execute(&app.db)
            .await?;
        let (first, second) = tokio::join!(secret(&app, "linear"), secret(&app, "linear"));
        assert_eq!(first?, "Bearer rotated");
        assert_eq!(second?, "Bearer rotated");
        assert_eq!(*fake.grants.lock().unwrap(), ["refresh_token"]);
        let stored: Bundle =
            sqlx::query_as("SELECT * FROM connection_credentials WHERE provider='linear'")
                .fetch_one(&app.db)
                .await?;
        let next = decode(&stored.open(&app.config, "linear", "active")?)?;
        assert_eq!(next.refresh, "refresh2");
        assert!(!next.writes);
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GithubStart {
    revision: i64,
    owner: Option<String>,
}

fn github_uri(app: &App) -> String {
    format!("{}/auth/github/callback", app.config.public_url)
}

pub(super) async fn github_start(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<GithubStart>,
) -> Response {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    let session = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let state = Uuid::new_v4().to_string();
    let (url, mut pending) = if let Some(cfg) = &app.config.github_app {
        let mut url = Url::parse(&format!(
            "https://github.com/apps/{}/installations/new",
            cfg.slug
        ))
        .unwrap();
        url.query_pairs_mut().append_pair("state", &state);
        (url, json!({"owner":cfg.owner,"app":cfg.id}))
    } else {
        let owner = req
            .owner
            .filter(|o| crate::providers::github::owner(o))
            .ok_or_else(|| ApiError::bad("Enter a GitHub organization or user login."))?;
        let (client, _) = app
            .config
            .github_client
            .as_ref()
            .ok_or_else(|| ApiError::bad("GitHub OAuth is disabled."))?;
        let verifier = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = Url::parse("https://github.com/login/oauth/authorize").unwrap();
        url.query_pairs_mut()
            .append_pair("client_id", client)
            .append_pair("redirect_uri", &github_uri(&app))
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        (url, json!({"owner":owner,"verifier":verifier}))
    };
    pending["state"] = json!(state);
    pending["revision"] = json!(req.revision);
    pending["expires"] = json!(Utc::now().timestamp() + 600);
    let saved=sqlx::query("UPDATE dashboard_session s SET github_authorization=$1 FROM workspace w WHERE s.id=$2 AND s.team_id=w.team_id AND s.generation=w.generation AND w.revision=$3")
    .bind(pending).bind(session.id).bind(req.revision).execute(&app.db).await?;
    if saved.rows_affected() != 1 {
        return Err(stale());
    }
    Ok(Json(json!({"url":url.as_str()})))
}

async fn github_exchange(app: &App, params: &[(&str, &str)]) -> anyhow::Result<Token> {
    let (client, secret) = app
        .config
        .github_client
        .as_ref()
        .context("missing GitHub client")?;
    let mut form = vec![
        ("client_id", client.as_str()),
        ("client_secret", secret.as_str()),
    ];
    form.extend_from_slice(params);
    Token::parse(&app.providers.github_token(&form).await?, false)
}

pub(super) async fn github_callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Redirect {
    if github_finish(&app, &headers, q).await.is_ok() {
        Redirect::to("/?github=connected")
    } else {
        Redirect::to("/?github=failed")
    }
}

async fn github_finish(app: &App, headers: &HeaderMap, q: Callback) -> Result<(), ApiError> {
    let session = auth::require(app, headers, false).await?;
    let pending:Value=sqlx::query_scalar("WITH pending AS (SELECT id,github_authorization AS data FROM dashboard_session
 WHERE id=$1 AND github_authorization->>'state'=$2 AND (github_authorization->>'expires')::bigint>extract(epoch from now()) FOR UPDATE)
 UPDATE dashboard_session s SET github_authorization=NULL FROM pending WHERE s.id=pending.id RETURNING pending.data")
    .bind(&session.id).bind(q.state).fetch_optional(&app.db).await?.ok_or_else(stale)?;
    let w = workspace(app).await?;
    if pending["revision"] != w.revision {
        return Err(stale());
    }
    let owner = pending["owner"].as_str().ok_or_else(stale)?;
    let binding = if let Some(id) = pending["app"].as_str() {
        let cfg = app
            .config
            .github_app
            .as_ref()
            .filter(|c| c.owner == owner && c.id == id)
            .ok_or_else(stale)?;
        let install = q.installation_id.filter(|i| *i > 0).ok_or_else(stale)?;
        if !matches!(q.setup_action.as_deref(), Some("install" | "update")) {
            return Err(stale());
        }
        let key =
            crate::providers::github::installation::prepare(&*app.providers, owner, id, &cfg.pem)
                .await?;
        if !key.starts_with(&format!("app:{id}:{install}:")) {
            return Err(stale());
        }
        Zeroizing::new(format!("server:{id}:{owner}:{install}"))
    } else {
        let verifier = pending["verifier"].as_str().ok_or_else(stale)?;
        let code = q
            .code
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .ok_or_else(stale)?;
        let token = github_exchange(
            app,
            &[
                ("code", &code),
                ("redirect_uri", &github_uri(app)),
                ("code_verifier", verifier),
            ],
        )
        .await?;
        token.encode()?
    };
    let id = Uuid::new_v4();
    let candidate = Candidate {
        session_id: session.id,
        generation: w.generation,
        selection: Selection::App(Target::Github(owner.into())),
        key: Bundle::seal(&app.config, "github", w.revision, &id.to_string(), &binding)?,
        expires: Instant::now() + TEST_TTL,
        supplied: true,
    };
    let _ = persist(app, headers, id, candidate).await?;
    Ok(())
}
