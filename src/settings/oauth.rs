//! Shared OAuth grants. Slack remains the dashboard identity.
use super::*;
use crate::oauth_flow::{self, Consent, Invalid, Pkce, Redeem, WORKSPACE};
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
    let spec = credentials::oauth(provider)?;
    let endpoint = Url::parse(&spec.authorization_url)?;
    ensure!(
        endpoint.scheme() == "https" && endpoint.query().is_none() && endpoint.fragment().is_none(),
        "invalid authorization URL"
    );
    let mut extra = Vec::with_capacity(spec.params.len());
    for (key, value) in &spec.params {
        ensure!(
            matches!(
                key.as_str(),
                "actor" | "prompt" | "access_type" | "audience"
            ),
            "unsupported authorization parameter"
        );
        extra.push((key.as_str(), value.as_str()));
    }
    // These providers never write without a declared write scope.
    let scope = oauth_flow::requested_scope(
        &spec.scopes,
        &spec.write_scopes,
        pending["writes"] == true,
        false,
        &spec.separator,
    )?;
    let proof = spec.pkce.then(Pkce::new);
    if let Some(proof) = &proof {
        pending["verifier"] = json!(proof.verifier.as_str());
    }
    Ok(WORKSPACE.authorization_url(Consent {
        endpoint,
        client_id,
        redirect_uri: &redirect_uri(app, provider),
        state,
        scope: scope.as_deref(),
        resource: None,
        challenge: proof.as_ref().map(|proof| proof.challenge.as_str()),
        extra: &extra,
    }))
}

pub(super) async fn start(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Start>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let (client, _) = client(&app, connection::id()).await?;
    let state = WORKSPACE.state.mint();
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
        let mut tokens = WORKSPACE.tokens(data).map_err(|invalid| match invalid {
            Invalid::Lifetime => anyhow!("invalid expiry"),
            _ => anyhow!("missing token"),
        })?;
        Ok(Self {
            access: std::mem::take(&mut *tokens.access),
            refresh: tokens
                .refresh
                .as_mut()
                .map(|token| std::mem::take(&mut **token))
                .context("missing token")?,
            expires: tokens.expires.context("invalid expiry")?,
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
        .filter(|code| WORKSPACE.accepts_code(code))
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
    let form = WORKSPACE.token_form(
        &oauth_flow::Client {
            id: client,
            secret: Some(secret),
            resource: None,
        },
        &match grant {
            Grant::Code { code, verifier } => Redeem::Code {
                code,
                redirect_uri: &uri,
                verifier,
            },
            Grant::Refresh(refresh) => Redeem::Refresh(refresh),
        },
    );
    let provider = credentials::oauth_form(provider)?.provider.as_str();
    let data = app.providers.oauth_token(provider, &form).await?;
    if oauth_flow::refresh_rejected(&data) {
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
    if oauth_flow::fresh(token.expires) {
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
    if oauth_flow::fresh(current.expires) {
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
mod tests {
    use super::*;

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
}
