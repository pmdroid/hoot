//! Shared OAuth grants. Slack remains the dashboard identity.
use super::*;
use axum::{extract::Query, response::Redirect};
use chrono::Utc;
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    pub(super) revision: i64,
    pub(super) writes: bool,
}
#[derive(Deserialize)]
pub(super) struct Callback {
    state: Option<String>,
    code: Option<String>,
    installation_id: Option<u64>,
    setup_action: Option<String>,
}

// Only host-registered providers can select a transport or callback. Metadata
// comes from the reviewed plugin build and never from the running JavaScript.
type Client = (String, Zeroizing<String>);

async fn client(app: &App, provider: &str) -> Result<Client, ApiError> {
    credentials::client(app, provider)
        .await?
        .ok_or_else(|| ApiError::bad("Configure the OAuth client in Apps first."))
}

fn redirect_uri(app: &App, provider: &str) -> String {
    // Keep registered callback URIs stable for all existing installations.
    format!("{}/auth/{provider}/callback", app.config.public_url)
}

fn consent(
    app: &App,
    provider: &str,
    client_id: &str,
    state: &str,
    pending: &mut Value,
) -> anyhow::Result<Url> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};

    let spec = credentials::oauth(provider)?;
    let mut url = Url::parse(&spec.authorization_url)?;
    ensure!(
        url.scheme() == "https" && url.query().is_none() && url.fragment().is_none(),
        "invalid authorization URL"
    );
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", &redirect_uri(app, provider))
            .append_pair("response_type", "code")
            .append_pair("state", state);
        for (key, value) in &spec.params {
            ensure!(
                matches!(
                    key.as_str(),
                    "actor" | "prompt" | "access_type" | "audience"
                ),
                "unsupported authorization parameter"
            );
            query.append_pair(key, value);
        }
        let mut scopes = spec.scopes.clone();
        if pending["writes"] == true {
            ensure!(!spec.write_scopes.is_empty(), "missing write scope");
            scopes.extend_from_slice(&spec.write_scopes);
        }
        if !scopes.is_empty() {
            query.append_pair("scope", &scopes.join(&spec.separator));
        }
        if spec.pkce {
            let verifier = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            query
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
            pending["verifier"] = json!(verifier);
        }
    }
    Ok(url)
}

pub(super) async fn start(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Start>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let (client, _) = client(&app, connection::id()).await?;
    let state = Uuid::new_v4().to_string();
    let mut pending = json!({"state":state,"writes":req.writes,"revision":req.revision,"expires":Utc::now().timestamp()+600});
    let url = consent(&app, connection::id(), &client, &state, &mut pending)?;
    pending["url"] = json!(url.as_str());
    let saved=sqlx::query("UPDATE dashboard_session s SET linear_authorization=$1 FROM workspace w WHERE s.id=$2 AND s.team_id=w.team_id AND s.generation=w.generation AND w.revision=$3")
 .bind(pending).bind(session.id).bind(req.revision).execute(&app.db).await?;
    if saved.rows_affected() != 1 {
        return Err(stale());
    }
    Ok(Json(json!({"url":url.as_str()})))
}

pub(super) async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Redirect {
    let start = std::time::Instant::now();
    let span = tracing::info_span!("connection", provider = connection::id());
    let result = tracing::Instrument::instrument(finish(&app, &headers, q), span).await;
    crate::diag::connection("oauth.callback", connection::id(), start, &result);
    if result.is_ok() {
        Redirect::to(&format!("/?{}=connected", connection::id()))
    } else {
        Redirect::to(&format!("/?{}=failed", connection::id()))
    }
}

async fn finish(app: &App, headers: &HeaderMap, q: Callback) -> Result<(), ApiError> {
    let session = auth::require(app, headers, false).await?;
    // Consume before exchanging the code. A second callback cannot modify settings.
    let pending:Value=sqlx::query_scalar("WITH pending AS (SELECT id,linear_authorization AS data FROM dashboard_session
 WHERE id=$1 AND linear_authorization->>'state'=$2 AND (linear_authorization->>'expires')::bigint>extract(epoch from now()) FOR UPDATE)
 UPDATE dashboard_session s SET linear_authorization=NULL FROM pending WHERE s.id=pending.id RETURNING pending.data")
 .bind(&session.id).bind(&q.state).fetch_optional(&app.db).await?.ok_or_else(stale)?;
    let w = workspace(app).await?;
    if pending["revision"] != w.revision {
        return Err(stale());
    }

    let token = redeem(app, connection::id(), q, &pending).await?;
    let id = Uuid::new_v4();
    let candidate = Candidate {
        session_id: session.id,
        generation: w.generation,
        selection: Selection::App(Target::Shared(connection::scope()?)),
        key: Bundle::seal(
            &app.config,
            connection::id(),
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
    Code {
        code: &'a str,
        verifier: Option<&'a str>,
    },
    Refresh(&'a str),
}

async fn redeem(
    app: &App,
    provider: &str,
    callback: Callback,
    pending: &Value,
) -> Result<Token, ApiError> {
    let code = callback
        .code
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or_else(stale)?;
    let verifier = pending["verifier"].as_str();
    if credentials::oauth(provider)?.pkce != verifier.is_some() {
        return Err(stale());
    }
    let creds = client(app, provider).await?;
    Ok(exchange(
        app,
        provider,
        &creds,
        Grant::Code {
            code: &code,
            verifier,
        },
        pending["writes"] == true,
    )
    .await?)
}

async fn exchange(
    app: &App,
    provider: &str,
    (client, secret): &Client,
    grant: Grant<'_>,
    writes: bool,
) -> anyhow::Result<Token> {
    let uri = redirect_uri(app, provider);
    let mut form = vec![
        ("client_id", client.as_str()),
        ("client_secret", secret.as_str()),
    ];
    match grant {
        Grant::Code { code, verifier } => {
            form.extend([
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &uri),
            ]);
            if let Some(verifier) = verifier {
                form.push(("code_verifier", verifier));
            }
        }
        Grant::Refresh(refresh) => {
            form.extend([("grant_type", "refresh_token"), ("refresh_token", refresh)])
        }
    }
    let provider = credentials::oauth_form(provider)?.provider.as_str();
    let data = app.providers.oauth_token(provider, &form).await?;
    if matches!(
        data["error"].as_str(),
        Some("bad_refresh_token" | "invalid_grant")
    ) {
        return Err(RefreshRejected.into());
    }
    Token::parse(&data, granted_writes(provider, &data, writes)?)
}

fn granted_writes(provider: &str, data: &Value, requested: bool) -> anyhow::Result<bool> {
    let spec = credentials::oauth(provider)?;
    if spec.scopes.is_empty() && spec.write_scopes.is_empty() {
        return Ok(false);
    }
    let Some(scope) = data.get("scope") else {
        return Ok(requested && !spec.write_scopes.is_empty());
    };
    let scopes: Vec<_> = match scope {
        Value::String(s) => s.split([',', ' ']).collect(),
        Value::Array(items) => items
            .iter()
            .map(Value::as_str)
            .collect::<Option<_>>()
            .context("invalid OAuth scopes")?,
        _ => anyhow::bail!("invalid OAuth scope"),
    };
    let granted = |s: &String| scopes.contains(&s.as_str());
    ensure!(spec.scopes.iter().all(granted), "missing read scope");
    Ok(requested && !spec.write_scopes.is_empty() && spec.write_scopes.iter().all(granted))
}

#[derive(Debug)]
pub(crate) struct RefreshRejected;

impl std::fmt::Display for RefreshRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OAuth refresh grant rejected")
    }
}

impl std::error::Error for RefreshRejected {}

#[derive(Debug)]
pub(crate) enum AuthorizationFailure {
    Reconnect,
    Unavailable,
}

impl std::fmt::Display for AuthorizationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Reconnect => "OAuth account needs reconnecting",
            Self::Unavailable => "OAuth refresh is temporarily unavailable",
        })
    }
}

impl std::error::Error for AuthorizationFailure {}

pub(super) async fn needs_reconnect(
    app: &App,
    provider: &str,
    revision: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT needs_reconnect FROM connection_credentials
         WHERE team_id=$1 AND provider=$2 AND revision=$3",
    )
    .bind(&app.config.team_id)
    .bind(provider)
    .bind(revision)
    .fetch_optional(&app.db)
    .await
    .map(Option::unwrap_or_default)
}

pub(super) async fn authorization(
    app: &App,
    provider: &str,
    revision: i64,
    raw: &str,
    write: bool,
) -> anyhow::Result<String> {
    let header = |token: Token| {
        ensure!(!write || token.writes, "write permission revoked");
        Ok(token.header())
    };
    let token = decode(raw)?;
    if token.expires > Utc::now().timestamp() + 120 {
        return header(token);
    }
    let start = std::time::Instant::now();
    let reason = match refresh(app, provider, revision).await {
        // Another worker already rotated the pair. Nothing was exchanged.
        Ok((token, false)) => return header(token),
        Ok((token, true)) => {
            crate::diag::connection_outcome("oauth.refresh", provider, start, None);
            return header(token);
        }
        Err(Refresh::Client | Refresh::Reconnect) => {
            crate::diag::connection_outcome(
                "oauth.refresh",
                provider,
                start,
                Some("refresh_failed"),
            );
            return Err(AuthorizationFailure::Reconnect.into());
        }
        Err(Refresh::Stale) => anyhow::bail!("connection changed"),
        Err(Refresh::Grant) => "temporarily_unavailable",
        Err(Refresh::Store) => "error",
    };
    crate::diag::connection_outcome("oauth.refresh", provider, start, Some(reason));
    Err(AuthorizationFailure::Unavailable.into())
}

/// Where a refresh failed. The grant step is the provider token exchange.
enum Refresh {
    Client,
    Grant,
    Reconnect,
    Stale,
    Store,
}

impl From<anyhow::Error> for Refresh {
    fn from(_: anyhow::Error) -> Self {
        Self::Store
    }
}

impl From<sqlx::Error> for Refresh {
    fn from(_: sqlx::Error) -> Self {
        Self::Store
    }
}

#[derive(sqlx::FromRow)]
struct RefreshBundle {
    #[sqlx(flatten)]
    bundle: Bundle,
    needs_reconnect: bool,
}

/// The current token and whether this call exchanged a grant.
async fn refresh(app: &App, provider: &str, revision: i64) -> Result<(Token, bool), Refresh> {
    // Never acquire another database connection while holding the refresh lock.
    let creds = credentials::client(app, provider)
        .await?
        .ok_or(Refresh::Client)?;
    // Refresh tokens rotate. Serialize only near expiry and reread after locking
    // so a concurrent worker can use the already refreshed pair.
    let mut tx = app.db.begin().await?;
    let (bundle, reconnect) = sqlx::query_as::<_, RefreshBundle>(
        "SELECT revision,key_id,nonce,ciphertext,needs_reconnect FROM connection_credentials
         WHERE provider=$3 AND team_id=$1 AND revision=$2 FOR UPDATE",
    )
    .bind(&app.config.team_id)
    .bind(revision)
    .bind(provider)
    .fetch_optional(&mut *tx)
    .await?
    .map(|row| (row.bundle, row.needs_reconnect))
    .ok_or(Refresh::Stale)?;
    if reconnect {
        return Err(Refresh::Reconnect);
    }
    let current = decode(&Zeroizing::new(bundle.open(
        &app.config,
        provider,
        "active",
    )?))?;
    if current.expires > Utc::now().timestamp() + 120 {
        return Ok((current, false));
    }
    let next = match exchange(
        app,
        provider,
        &creds,
        Grant::Refresh(&current.refresh),
        current.writes,
    )
    .await
    {
        Ok(token) => token,
        Err(error) if error.is::<RefreshRejected>() => {
            sqlx::query(
                "UPDATE connection_credentials SET needs_reconnect=true
                 WHERE team_id=$1 AND provider=$2 AND revision=$3",
            )
            .bind(&app.config.team_id)
            .bind(provider)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Err(Refresh::Reconnect);
        }
        Err(_) => return Err(Refresh::Grant),
    };
    let sealed = Bundle::seal(&app.config, provider, revision, "active", &next.encode()?)?;
    sqlx::query("UPDATE connection_credentials SET key_id=$1,nonce=$2,ciphertext=$3 WHERE team_id=$4 AND provider=$6 AND revision=$5")
 .bind(sealed.key_id).bind(sealed.nonce).bind(sealed.ciphertext).bind(&app.config.team_id).bind(revision).bind(provider).execute(&mut *tx).await?;
    tx.commit().await?;
    // Persist the rotated pair before touching workspace settings. The
    // encrypted write bit fences commits even if this projection fails.
    if provider == connection::id() && current.writes && !next.writes {
        sqlx::query("UPDATE workspace SET linear_writes=false,revision=revision+1
          WHERE team_id=$1 AND generation=$2 AND linear_key_revision=$3 AND linear_oauth AND linear_writes")
        .bind(&app.config.team_id).bind(app.config.generation).bind(revision).execute(&app.db).await?;
    }
    Ok((next, true))
}

#[cfg(test)]
pub(crate) async fn expire_fixture(app: &App, provider: &str) -> anyhow::Result<i64> {
    let bundle = stored_bundle(app, provider, None).await?;
    let mut token = decode(&Zeroizing::new(bundle.open(
        &app.config,
        provider,
        "active",
    )?))?;
    token.expires = 0;
    let sealed = Bundle::seal(
        &app.config,
        provider,
        bundle.revision,
        "active",
        &token.encode()?,
    )?;
    sqlx::query(
        "UPDATE connection_credentials SET key_id=$1,nonce=$2,ciphertext=$3
                WHERE team_id=$4 AND provider=$5 AND revision=$6",
    )
    .bind(sealed.key_id)
    .bind(sealed.nonce)
    .bind(sealed.ciphertext)
    .bind(&app.config.team_id)
    .bind(provider)
    .bind(bundle.revision)
    .execute(&app.db)
    .await?;
    Ok(bundle.revision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returned_scopes_only_narrow_consent() -> anyhow::Result<()> {
        let writes =
            |scope: Value, requested| granted_writes("linear", &json!({"scope":scope}), requested);
        assert!(writes(json!("read,write"), true)?);
        assert!(!writes(json!("read write"), false)?);
        assert!(!writes(json!(["read", "issues:create"]), true)?);
        assert!(writes(json!("write"), true).is_err());
        assert!(writes(json!(null), true).is_err());
        Ok(())
    }

    #[test]
    fn token_rule_edges() -> anyhow::Result<()> {
        let parsed = |change: &dyn Fn(&mut Value)| {
            let mut data =
                json!({"access_token":"access","refresh_token":"refresh","expires_in":121});
            change(&mut data);
            Token::parse(&data, true)
        };
        let now = Utc::now().timestamp();
        let token = parsed(&|_| {})?;
        assert!((now + 121..=now + 123).contains(&token.expires));
        assert!(token.writes);
        assert_eq!(token.header(), "Bearer access");
        assert_eq!(
            token.encode()?.as_str(),
            format!(
                r#"oauth:{{"access":"access","refresh":"refresh","expires":{},"writes":true}}"#,
                token.expires
            )
        );
        // No length limit applies to these tokens.
        let long = "a".repeat(10_000);
        assert!(parsed(&|data| data["access_token"] = json!(long)).is_ok());
        assert!(parsed(&|data| data["refresh_token"] = json!(long)).is_ok());
        assert!(parsed(&|data| data["token_type"] = json!("mac")).is_ok());
        for (key, bad) in [
            ("access_token", json!("")),
            ("access_token", json!("two words")),
            ("access_token", json!("line\nbreak")),
            ("access_token", json!(7)),
            ("access_token", json!(null)),
            ("refresh_token", json!("")),
            ("refresh_token", json!("two words")),
            ("refresh_token", json!(null)),
            ("expires_in", json!(120)),
            ("expires_in", json!(0)),
            ("expires_in", json!("3600")),
            ("expires_in", json!(3600.5)),
            ("expires_in", json!(null)),
            ("expires_in", json!(i64::MAX)),
        ] {
            assert!(
                parsed(&|data| data[key] = bad.clone()).is_err(),
                "{key}: {bad}"
            );
        }
        for missing in ["access_token", "refresh_token", "expires_in"] {
            assert!(
                parsed(&|data| drop(data.as_object_mut().unwrap().remove(missing))).is_err(),
                "{missing}"
            );
        }
        assert!(decode(r#"{"access":"a","refresh":"r","expires":0,"writes":false}"#).is_err());
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn consent_keeps_its_wire_order_and_refuses_writes_without_a_write_scope(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let app = crate::fixtures::app(db).await;
        let names = |url: &Url| {
            url.query_pairs()
                .map(|(name, _)| name.into_owned())
                .collect::<Vec<_>>()
        };
        let mut pending = json!({"writes":true});
        let linear = consent(&app, "linear", "client", "state", &mut pending)?;
        assert_eq!(
            names(&linear),
            [
                "client_id",
                "redirect_uri",
                "response_type",
                "state",
                "actor",
                "scope"
            ]
        );
        let params: HashMap<_, _> = linear.query_pairs().collect();
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["state"], "state");
        assert_eq!(params["scope"], "read,write");
        assert!(pending["verifier"].is_null());

        let mut pending = json!({"writes":false});
        let github = consent(&app, "github", "client", "state", &mut pending)?;
        assert_eq!(
            names(&github),
            [
                "client_id",
                "redirect_uri",
                "response_type",
                "state",
                "code_challenge",
                "code_challenge_method"
            ]
        );
        assert_eq!(pending["verifier"].as_str().map(str::len), Some(43));
        // Write consent needs a declared write scope.
        let mut pending = json!({"writes":true});
        assert!(consent(&app, "github", "client", "state", &mut pending).is_err());
        assert!(pending["verifier"].is_null());
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn database_clients_refresh_prior_grants_without_environment(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        use std::sync::Arc;
        let mut app = crate::fixtures::app(db.clone()).await;
        let config = Arc::get_mut(&mut app.config).unwrap();
        config.linear_client = None;
        config.github_client = None;
        let fake = Arc::new(crate::fixtures::FakeProviders::default());
        app.providers = fake.clone();
        let fields = std::collections::BTreeMap::from([
            ("client_id".into(), Zeroizing::new(b"test-client".to_vec())),
            (
                "client_secret".into(),
                Zeroizing::new(b"test-secret".to_vec()),
            ),
        ]);
        for (provider, plugin, refresh) in [
            ("linear", "linear", "refresh1"),
            ("github", "github_oauth", "gh-refresh"),
        ] {
            let old = Token {
                access: "expired".into(),
                refresh: refresh.into(),
                expires: 0,
                writes: false,
            };
            let sealed = Bundle::seal(&app.config, provider, 1, "active", &old.encode()?)?;
            sqlx::query(
                "INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext)
                 VALUES('T1',$1,1,$2,$3,$4)",
            )
            .bind(provider)
            .bind(sealed.key_id)
            .bind(sealed.nonce)
            .bind(sealed.ciphertext)
            .execute(&db)
            .await?;
            let mut tx = db.begin().await?;
            vault::replace(&app, &mut tx, plugin, "shared", 2, &fields).await?;
            tx.commit().await?;
            let refreshed = authorization(&app, provider, 1, &old.encode()?, false).await?;
            assert_eq!(refreshed, "Bearer rotated");
        }
        assert_eq!(
            *fake.grants.lock().unwrap(),
            ["refresh_token", "github-refresh"]
        );
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn consent_preserves_registered_redirects_scopes_and_pkce(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest, Sha256};
        let app = crate::fixtures::app(db).await;
        let mut pending = json!({"writes":false});
        let linear = consent(&app, "linear", "client", "state", &mut pending)?;
        let params: HashMap<_, _> = linear.query_pairs().collect();
        assert_eq!(params["scope"], "read");
        assert_eq!(params["actor"], "app");
        assert_eq!(
            params["redirect_uri"],
            "https://hoot.example/auth/linear/callback"
        );
        assert!(pending["verifier"].is_null());
        let github = consent(&app, "github", "client", "state", &mut pending)?;
        let params: HashMap<_, _> = github.query_pairs().collect();
        assert_eq!(
            params["redirect_uri"],
            "https://hoot.example/auth/github/callback"
        );
        assert!(!params.contains_key("scope"));
        let verifier = pending["verifier"].as_str().unwrap();
        assert!(!github.as_str().contains(verifier));
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(
            params["code_challenge"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
        );
        assert!(consent(&app, "unknown", "client", "state", &mut pending).is_err());
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn pending_read_only_callback_survives_restart(db: sqlx::PgPool) -> anyhow::Result<()> {
        let old = crate::fixtures::app(db.clone()).await;
        let headers = auth::admin_headers(&old).await;
        let revision = workspace(&old).await?.revision;
        let pending = json!({"state":"existing","writes":false,"revision":revision,"expires":Utc::now().timestamp()+600});
        sqlx::query("UPDATE dashboard_session SET linear_authorization=$1")
            .bind(pending)
            .execute(&db)
            .await?;
        drop(old);
        let app = crate::fixtures::app(db).await;
        let callback = || Callback {
            state: Some("existing".into()),
            code: Some("good".into()),
            installation_id: None,
            setup_action: None,
        };
        finish(&app, &headers, callback())
            .await
            .map_err(|_| anyhow!("callback failed"))?;
        assert!(finish(&app, &headers, callback()).await.is_err());
        assert_eq!(secret(&app, "linear").await?, "Bearer original");
        assert!(!workspace(&app).await?.linear_writes);
        assert!(load_secret(&app, "linear", None, true).await.is_err());
        Ok(())
    }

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
        let before = stored_bundle(&app, "linear", None).await?;
        sqlx::raw_sql("UPDATE workspace SET active=true;
            INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
            VALUES ('T1',1,'C1','ops',true,1,'mentions','{}'),('T1',1,'C2','other',true,2,'mentions','{linear}')").execute(&app.db).await?;
        assert_eq!(run_secret(&app, "linear", 1).await?.as_str(), pair);
        assert!(run_secret(&app, "linear", 2).await.is_err());
        assert!(run_secret(&app, "linear", 3).await.is_err());
        sqlx::query("UPDATE channel_grants SET connection_revision=99 WHERE plugin_id='linear'")
            .execute(&app.db)
            .await?;
        assert!(run_secret(&app, "linear", 1).await.is_err());
        assert_eq!(
            stored_bundle(&app, "linear", None).await?.ciphertext,
            before.ciphertext
        );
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
        assert!(load_secret(&app, "linear", None, true).await.is_err());
        // A write-enabled grant can lose write scope during renewal.
        let mut token = token;
        token.writes = true;
        let old = Bundle::seal(&app.config, "linear", 1, "active", &token.encode()?)?;
        sqlx::query(
            "UPDATE connection_credentials SET nonce=$1,ciphertext=$2 WHERE provider='linear'",
        )
        .bind(old.nonce)
        .bind(old.ciphertext)
        .execute(&app.db)
        .await?;
        sqlx::query("UPDATE workspace SET linear_writes=true,linear_scope='workspace'")
            .execute(&app.db)
            .await?;
        *fake.refresh_scope.lock().unwrap() = Some("read".into());
        assert!(load_secret(&app, "linear", None, true).await.is_err());
        assert!(!workspace(&app).await?.linear_writes);
        assert_eq!(secret(&app, "linear").await?, "Bearer rotated");
        assert!(load_secret(&app, "linear", None, true).await.is_err());
        assert_eq!(fake.grants.lock().unwrap().len(), 2);
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GithubStart {
    pub(super) revision: i64,
    pub(super) owner: Option<String>,
}

pub(super) async fn github_start(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<GithubStart>,
) -> Response {
    begin_github(app, headers, parse(body)?, None).await
}

pub(super) async fn begin_github(
    app: App,
    headers: HeaderMap,
    req: GithubStart,
    installation: Option<bool>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let state = Uuid::new_v4().to_string();
    let cfg = credentials::github_app(&app).await?;
    if installation == Some(true) && cfg.is_none() {
        return Err(ApiError::bad("Configure the GitHub App first."));
    }
    let (url, mut pending) = if let Some(cfg) = cfg.filter(|_| installation != Some(false)) {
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
            .filter(|o| crate::broker::connection::valid_resource("github", o))
            .ok_or_else(|| ApiError::bad("Enter a GitHub organization or user login."))?;
        let (client, _) = client(&app, "github").await?;
        let mut pending = json!({"owner":owner});
        let url = consent(&app, "github", &client, &state, &mut pending)?;
        (url, pending)
    };
    pending["state"] = json!(state);
    pending["revision"] = json!(req.revision);
    pending["expires"] = json!(Utc::now().timestamp() + 600);
    pending["url"] = json!(url.as_str());
    let saved=sqlx::query("UPDATE dashboard_session s SET github_authorization=$1 FROM workspace w WHERE s.id=$2 AND s.team_id=w.team_id AND s.generation=w.generation AND w.revision=$3")
    .bind(pending).bind(session.id).bind(req.revision).execute(&app.db).await?;
    if saved.rows_affected() != 1 {
        return Err(stale());
    }
    Ok(Json(json!({"url":url.as_str()})))
}

pub(super) async fn github_callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Redirect {
    let start = std::time::Instant::now();
    let span = tracing::info_span!("connection", provider = "github");
    let result = tracing::Instrument::instrument(github_finish(&app, &headers, q), span).await;
    crate::diag::connection("oauth.callback", "github", start, &result);
    if result.is_ok() {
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
    .bind(&session.id).bind(&q.state).fetch_optional(&app.db).await?.ok_or_else(stale)?;
    let w = workspace(app).await?;
    if pending["revision"] != w.revision {
        return Err(stale());
    }
    let owner = pending["owner"].as_str().ok_or_else(stale)?;
    let binding = if let Some(id) = pending["app"].as_str() {
        let cfg = credentials::github_app(app)
            .await?
            .filter(|c| c.owner == owner && c.id == id)
            .ok_or_else(stale)?;
        let install = q.installation_id.filter(|i| *i > 0).ok_or_else(stale)?;
        if !matches!(q.setup_action.as_deref(), Some("install" | "update")) {
            return Err(stale());
        }
        let key =
            crate::broker::connection::prepare(&*app.providers, "github", owner, id, &cfg.pem)
                .await?;
        if !key.starts_with(&format!("app:{id}:{install}:")) {
            return Err(stale());
        }
        Zeroizing::new(format!("server:{id}:{owner}:{install}"))
    } else {
        redeem(app, "github", q, &pending).await?.encode()?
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
