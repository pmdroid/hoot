//! Opt-in member OAuth, independent of shared Apps and the Paws transport.
//! The approved provider descriptor is host code, never plugin/user input.
use super::*;
use crate::broker::personal_oauth::{PersonalBinding, PersonalConsent, StartProof};
use crate::oauth_flow::{self, Consent, PERSONAL, Presented, Redeem};
use axum::{
    extract::{Path, Query},
    response::IntoResponse,
};
use chrono::Utc;
use url::Url;

pub(super) const PROVIDER: &str = "linear";
const AUTHORIZE: &str = "https://linear.app/oauth/authorize";
const TOKEN: &str = "https://api.linear.app/oauth/token";
const GRAPHQL: &str = "https://api.linear.app/graphql";
const SCOPE: &str = "read,issues:create";
const MAX_RESPONSE: usize = 32 * 1024;
/// The member's own connection. It is host-owned and independent of any
/// shared workspace connection; the registration digest in every sealing
/// purpose plays the part a shared connection's revision used to.
const CONNECTION: &str = "personal";

pub(crate) mod handoff;

#[derive(Clone)]
pub(crate) struct PersonalOAuthConfig {
    client_id: String,
    organization_id: Uuid,
    handoff: Option<handoff::Destination>,
}

impl PersonalOAuthConfig {
    pub(crate) fn from_env() -> anyhow::Result<Option<Self>> {
        let handoff = handoff::Destination::from_env()?;
        let client = std::env::var("HOOT_PERSONAL_LINEAR_CLIENT_ID");
        let organization = std::env::var("HOOT_PERSONAL_LINEAR_ORGANIZATION_ID");
        match (client, organization) {
            (Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent))
                if handoff.is_none() =>
            {
                Ok(None)
            }
            (Ok(client_id), Ok(organization)) => {
                ensure!(valid_token(&client_id), "invalid personal OAuth client ID");
                let organization_id = Uuid::parse_str(&organization)
                    .context("invalid personal OAuth organization ID")?;
                ensure!(
                    !organization_id.is_nil(),
                    "invalid personal OAuth organization ID"
                );
                Ok(Some(Self {
                    client_id,
                    organization_id,
                    handoff,
                }))
            }
            _ => anyhow::bail!("configure both personal OAuth client and organization IDs"),
        }
    }

    fn redirect(&self, public_url: &str) -> String {
        format!("{public_url}/auth/me/plugins/{PROVIDER}/callback")
    }

    pub(super) fn registration(&self, public_url: &str) -> anyhow::Result<String> {
        let descriptor = serde_json::to_string(&(
            "personal-oauth-user/v1",
            PROVIDER,
            &self.client_id,
            self.organization_id,
            self.redirect(public_url),
            AUTHORIZE,
            TOKEN,
            GRAPHQL,
            SCOPE,
        ))?;
        Ok(crate::broker::state_digest(&descriptor))
    }

    fn authorization(&self, public_url: &str, proof: &StartProof) -> anyhow::Result<Url> {
        Ok(PERSONAL.authorization_url(Consent {
            endpoint: Url::parse(AUTHORIZE)?,
            client_id: &self.client_id,
            redirect_uri: &self.redirect(public_url),
            state: &proof.state,
            scope: Some(SCOPE),
            resource: None,
            challenge: Some(&proof.challenge),
            extra: &[],
        }))
    }
}

async fn approved<'a>(app: &'a App, provider: &str) -> Result<&'a PersonalOAuthConfig, ApiError> {
    let config = app
        .config
        .personal_oauth
        .as_ref()
        .filter(|_| provider == PROVIDER)
        .ok_or_else(ApiError::forbidden)?;
    // A shared app-actor registration and its callbacks cannot be
    // repurposed, where one is still declared for this provider.
    if !app.config.public_url.starts_with("https://")
        || (credentials::oauth(provider).is_ok()
            && credentials::client(app, provider)
                .await?
                .is_some_and(|(id, _)| id == config.client_id))
    {
        return Err(ApiError::forbidden());
    }
    Ok(config)
}

fn binding(app: &App, session: &auth::Session, provider: &str) -> PersonalBinding {
    PersonalBinding {
        workspace: app.config.team_id.clone(),
        workspace_generation: app.config.generation,
        member: session.actor.clone(),
        provider: provider.to_owned(),
        connection: CONNECTION.into(),
    }
}

pub(super) async fn start(
    State(app): State<App>,
    Path(provider): Path<String>,
    headers: HeaderMap,
) -> Response {
    let config = approved(&app, &provider).await?;
    let session = auth::member_session(&app, &headers, true).await?;
    let bound = binding(&app, &session, &provider);
    let store = personal_grants::PersonalStore::new(&app, bound.clone())?
        .for_registration(config.registration(&app.config.public_url)?);
    let (pending, proof) = PersonalConsent::new(
        bound,
        session.id,
        store.fence().await?,
        Utc::now().timestamp(),
    )?;
    let url = config.authorization(&app.config.public_url, &proof)?;
    store.persist(pending).await?;
    Ok(Json(json!({"url":url.as_str()})))
}

#[derive(Deserialize)]
pub(super) struct Callback {
    state: Option<String>,
    code: Option<String>,
}

pub(super) async fn callback(
    State(app): State<App>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> impl IntoResponse {
    let connected = finish(&app, &provider, &headers, q).await.is_ok();
    let (status, message) = if connected {
        (
            StatusCode::OK,
            "Your personal account is connected. You can close this tab.",
        )
    } else {
        (
            StatusCode::FORBIDDEN,
            "Could not connect your personal account. Start again from Hoot.",
        )
    };
    (
        status,
        [
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            ("x-content-type-options", "nosniff"),
        ],
        message,
    )
}

fn valid_token(value: &str) -> bool {
    PERSONAL.token.text.accepts(value)
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Zeroizing<String>,
    refresh_token: Zeroizing<String>,
    expires_in: i64,
    scope: String,
    token_type: String,
}

#[derive(Deserialize, Serialize)]
struct VerifiedGrant {
    access_token: Zeroizing<String>,
    refresh_token: Zeroizing<String>,
    expires_at: i64,
    organization_id: Uuid,
    actor_id: Uuid,
}

impl TokenResponse {
    fn expiry(&self, now: i64) -> anyhow::Result<i64> {
        let mut actual: Vec<_> = self
            .scope
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
            .collect();
        actual.sort_unstable();
        ensure!(
            actual == ["issues:create", "read"]
                && PERSONAL
                    .token
                    .admits(&Presented {
                        token_type: Some(&self.token_type),
                        access: &self.access_token,
                        refresh: Some(&self.refresh_token),
                        expires_in: Some(self.expires_in),
                        scope: Some(&self.scope),
                    })
                    .is_ok(),
            "unexpected personal OAuth token"
        );
        now.checked_add((self.expires_in - 30).min(86_400))
            .context("invalid token lifetime")
    }
}

#[derive(Deserialize)]
struct Viewer {
    id: Uuid,
    app: bool,
    active: bool,
    guest: bool,
    organization: Organization,
}

#[derive(Deserialize)]
struct Organization {
    id: Uuid,
}

fn viewer(body: Value, organization_id: Uuid) -> anyhow::Result<Uuid> {
    ensure!(
        body.get("errors").is_none(),
        "personal OAuth viewer unavailable"
    );
    let actor: Viewer = serde_json::from_value(body["data"]["viewer"].clone())?;
    ensure!(
        !actor.id.is_nil()
            && !actor.app
            && actor.active
            && !actor.guest
            && actor.organization.id == organization_id,
        "wrong personal OAuth actor"
    );
    Ok(actor.id)
}

async fn response<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
) -> anyhow::Result<T> {
    ensure!(
        response.status().is_success(),
        "personal OAuth provider rejected request"
    );
    let mut data = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= MAX_RESPONSE - data.len(),
            "personal OAuth response too large"
        );
        data.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&data)?)
}

async fn finish(
    app: &App,
    provider: &str,
    headers: &HeaderMap,
    q: Callback,
) -> Result<(), ApiError> {
    let config = approved(app, provider).await?;
    let session = auth::member_session(app, headers, false).await?;
    let (state, code) = q.state.zip(q.code).ok_or_else(stale)?;
    let code = Zeroizing::new(code);
    if !PERSONAL.accepts_code(&code) {
        return Err(stale());
    }
    let bound = binding(app, &session, provider);
    let store = personal_grants::PersonalStore::new(app, bound.clone())?
        .for_registration(config.registration(&app.config.public_url)?);
    let pending = store
        .consume(&state, &session.id)
        .await?
        .ok_or_else(stale)?;
    let fence = store.fence().await?;
    let permit =
        pending.authorize_exchange(&state, &bound, &session.id, fence, Utc::now().timestamp())?;
    let uri = config.redirect(&app.config.public_url);
    // PKCE is the proof for this separate user-actor registration.
    // The client uses HTTPS and refuses redirects, including on token POST.
    let token: TokenResponse = response(
        app.http
            .post(TOKEN)
            .form(&PERSONAL.token_form(
                &oauth_flow::Client {
                    id: &config.client_id,
                    secret: None,
                    resource: None,
                },
                &Redeem::Code {
                    code: &code,
                    redirect_uri: &uri,
                    verifier: Some(&permit.verifier),
                },
            ))
            .send()
            .await
            .map_err(anyhow::Error::from)?,
    )
    .await?;
    let expiry = token.expiry(Utc::now().timestamp())?;
    let body = response(app.http.post(GRAPHQL)
        .bearer_auth(token.access_token.as_str())
        .json(&json!({"query":"query HootPersonalViewer { viewer { id app active guest organization { id } } }"}))
        .send().await.map_err(anyhow::Error::from)?).await?;
    let actor_id = viewer(body, config.organization_id)?;
    let current = auth::member_session(app, headers, false).await?;
    if current.id != session.id || Utc::now().timestamp() >= expiry {
        return Err(stale());
    }
    permit.commit_guard(&binding(app, &current, provider), fence)?;
    let sealed = Zeroizing::new(
        serde_json::to_string(&VerifiedGrant {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at: expiry,
            organization_id: config.organization_id,
            actor_id,
        })
        .map_err(anyhow::Error::from)?,
    );
    store.save_consent(fence, &sealed, &current.id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> PersonalOAuthConfig {
        PersonalOAuthConfig {
            client_id: "personal-fixture".into(),
            organization_id: Uuid::from_u128(1),
            handoff: None,
        }
    }

    #[test]
    fn consent_is_for_the_user_actor_and_distinct_callback() -> anyhow::Result<()> {
        let target = config().authorization(
            "https://hoot.example",
            &StartProof {
                state: Zeroizing::new("state".into()),
                challenge: "challenge".into(),
            },
        )?;
        let params: std::collections::BTreeMap<_, _> = target.query_pairs().collect();
        assert_eq!(params["actor"], "user");
        assert_eq!(params["scope"], "read,issues:create");
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(
            params["redirect_uri"],
            "https://hoot.example/auth/me/plugins/linear/callback"
        );
        assert_ne!(
            config().registration("https://hoot.example")?,
            config().registration("https://other.example")?,
        );
        Ok(())
    }

    #[test]
    fn token_requires_exact_scopes_and_proven_lifetime() -> anyhow::Result<()> {
        let mut token: TokenResponse = serde_json::from_value(json!({
            "access_token":"fixture", "refresh_token":"refresh-fixture", "expires_in":3600, "scope":"read issues:create", "token_type":"Bearer",
        }))?;
        assert_eq!(token.expiry(200)?, 3770);
        token.scope = "read,issues:create,write".into();
        assert!(token.expiry(200).is_err());
        token.scope = SCOPE.into();
        token.expires_in = 60;
        assert!(token.expiry(200).is_err());
        Ok(())
    }

    #[test]
    fn consent_keeps_its_exact_wire_order() -> anyhow::Result<()> {
        let target = config().authorization(
            "https://hoot.example",
            &StartProof {
                state: Zeroizing::new("state".into()),
                challenge: "challenge".into(),
            },
        )?;
        assert_eq!(
            target.as_str(),
            "https://linear.app/oauth/authorize?client_id=personal-fixture\
             &redirect_uri=https%3A%2F%2Fhoot.example%2Fauth%2Fme%2Fplugins%2Flinear%2Fcallback\
             &response_type=code&actor=user&scope=read%2Cissues%3Acreate&prompt=consent\
             &state=state&code_challenge=challenge&code_challenge_method=S256"
        );
        Ok(())
    }

    #[test]
    fn token_rule_edges() {
        let full = json!({
            "access_token":"fixture", "refresh_token":"refresh-fixture", "expires_in":61,
            "scope":"issues:create,read", "token_type":"bearer",
        });
        let lifetime = |change: &dyn Fn(&mut Value)| {
            let mut changed = full.clone();
            change(&mut changed);
            serde_json::from_value::<TokenResponse>(changed)
                .map_err(anyhow::Error::from)
                .and_then(|token| token.expiry(1000))
        };
        let accepted =
            |key: &'static str, value: Value| lifetime(&|data| data[key] = value.clone()).is_ok();
        // Thirty seconds are held back and a day is the most ever trusted.
        assert_eq!(lifetime(&|_| {}).unwrap(), 1031);
        assert_eq!(
            lifetime(&|data| data["expires_in"] = json!(1_000_000)).unwrap(),
            87_400
        );
        assert!(accepted("token_type", json!("BEARER")));
        assert!(accepted("scope", json!(" read\tissues:create ")));
        assert!(accepted("access_token", json!("a".repeat(4096))));
        assert!(accepted("unknown", json!("ignored")));
        for (key, bad) in [
            ("token_type", json!("mac")),
            ("token_type", json!(null)),
            ("scope", json!("read")),
            ("scope", json!("read,issues:create,read")),
            ("scope", json!(["read", "issues:create"])),
            ("scope", json!(null)),
            ("expires_in", json!(60)),
            ("expires_in", json!("3600")),
            ("expires_in", json!(null)),
            ("access_token", json!("")),
            ("access_token", json!("a".repeat(4097))),
            ("access_token", json!("two words")),
            ("access_token", json!(7)),
            ("refresh_token", json!("")),
            ("refresh_token", json!("a".repeat(4097))),
            ("refresh_token", json!("line\nbreak")),
            ("refresh_token", json!(null)),
        ] {
            assert!(!accepted(key, bad.clone()), "{key}: {bad}");
        }
        for missing in [
            "access_token",
            "refresh_token",
            "expires_in",
            "scope",
            "token_type",
        ] {
            assert!(
                lifetime(&|data| drop(data.as_object_mut().unwrap().remove(missing))).is_err(),
                "{missing}"
            );
        }
        // The same text rule guards the authorization code and the client ID.
        assert!(valid_token("code"));
        for bad in ["", "two words", "line\nbreak"] {
            assert!(!valid_token(bad), "{bad:?}");
        }
        assert!(!valid_token(&"c".repeat(4097)));
    }

    #[test]
    fn viewer_must_be_an_active_non_guest_human_in_the_configured_organization()
    -> anyhow::Result<()> {
        let org = config().organization_id;
        let actor = Uuid::from_u128(2);
        let valid = json!({"data":{"viewer":{
            "id":actor,"app":false,"active":true,"guest":false,"organization":{"id":org},
        }}});
        assert_eq!(viewer(valid.clone(), org)?, actor);
        assert!(viewer(valid.clone(), Uuid::from_u128(3)).is_err());
        for (field, value) in [("app", true), ("guest", true), ("active", false)] {
            let mut invalid = valid.clone();
            invalid["data"]["viewer"][field] = json!(value);
            assert!(viewer(invalid, org).is_err());
        }
        let mut partial = valid;
        partial["errors"] = json!([{"message":"synthetic"}]);
        assert!(viewer(partial, org).is_err());
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn member_start_is_distinct_from_shared_admin_and_callback_is_private(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let app = crate::fixtures::app(db.clone()).await;
        let headers = auth::test_headers(&app, "U2").await;
        assert!(auth::require(&app, &headers, true).await.is_err());
        assert!(
            start(State(app.clone()), Path("linear".into()), headers.clone())
                .await
                .is_err()
        );
        let configured = |personal| -> anyhow::Result<App> {
            let mut fixture = crate::fixtures::config();
            fixture.personal_oauth = Some(personal);
            let mut app = App::new(db.clone(), fixture)?;
            app.slack = std::sync::Arc::new(crate::fixtures::FakeSlack::default());
            Ok(app)
        };
        let app = configured(config())?;
        let Json(body) = start(State(app.clone()), Path("linear".into()), headers.clone())
            .await
            .map_err(|e| anyhow!("{e:?}"))?;
        let url = Url::parse(body["url"].as_str().context("consent URL")?)?;
        let state = url
            .query_pairs()
            .find(|(name, _)| name == "state")
            .context("state")?
            .1
            .into_owned();
        let callback = || Callback {
            state: Some(state.clone()),
            code: Some("fixture-never-exchanged".into()),
        };
        let other = auth::test_headers(&app, "U3").await;
        assert!(finish(&app, "linear", &other, callback()).await.is_err());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM personal_plugin_oauth_pending")
            .fetch_one(&db)
            .await?;
        assert_eq!(count, 1);
        // Changing the registration after consent invalidates the stored PKCE
        // material before network exchange. The consumed state is not revived.
        let app = configured(PersonalOAuthConfig {
            client_id: "rotated-fixture".into(),
            ..config()
        })?;
        assert!(finish(&app, "linear", &headers, callback()).await.is_err());
        assert!(finish(&app, "linear", &headers, callback()).await.is_err());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM personal_plugin_oauth_pending")
            .fetch_one(&db)
            .await?;
        assert_eq!(count, 0);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM personal_plugin_grants WHERE ciphertext IS NOT NULL",
        )
        .fetch_one(&db)
        .await?;
        assert_eq!(count, 0);
        Ok(())
    }
}
