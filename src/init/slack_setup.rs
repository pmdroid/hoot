//! A fresh Slack app is created once, then installed by the operator's
//! browser. This listener is separate from dashboard OIDC and exists only
//! during init. No configuration token is written to disk.
use super::{BOT_SCOPES, SlackIds, id_like, new_key, slack_ids, token};
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{
    Router,
    extract::{Query, State, rejection::QueryRejection},
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use axum_server::tls_rustls::RustlsConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Write,
    net::{SocketAddr, TcpListener},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;
use url::Url;
use zeroize::Zeroizing;

// The routers below repeat this path as a literal, because the login sweep in
// pilot.rs reads route paths from the source. The tests hit CALLBACK on them.
pub(super) const CALLBACK: &str = "/auth/slack/install/callback";

pub(super) struct AppCredentials {
    id: String,
    client_id: String,
    client_secret: Zeroizing<String>,
    app_token: Zeroizing<String>,
}

impl AppCredentials {
    fn parse(data: &Value, id: String) -> Result<Self> {
        let credentials = &data["credentials"];
        let client_id = valid_secret(&credentials["client_id"], "client ID")?;
        ensure!(
            client_id.contains('.') && client_id.chars().all(|c| c.is_ascii_digit() || c == '.'),
            "Slack returned an invalid client ID"
        );
        Ok(Self {
            id,
            client_id,
            client_secret: Zeroizing::new(valid_secret(
                &credentials["client_secret"],
                "client secret",
            )?),
            app_token: Zeroizing::new(token(
                valid_secret(&data["app_token"], "app token")?,
                "xapp-",
                "app token",
            )?),
        })
    }
}

fn valid_secret(value: &Value, label: &str) -> Result<String> {
    let value = value
        .as_str()
        .context(format!("Slack returned no {label}"))?;
    ensure!(
        !value.is_empty()
            && value.len() <= 4096
            && value.bytes().all(|b| b.is_ascii_graphic() && b != b'\''),
        "Slack returned an invalid {label}"
    );
    Ok(value.to_owned())
}

// Never print a request/response, headers, provider error body, callback query,
// or an HTTP error which could contain a URL. No redirects or automatic retries.
pub(super) fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()?)
}

async fn slack_response(request: reqwest::RequestBuilder, operation: &str) -> Result<Value> {
    let response = request
        .send()
        .await
        .map_err(|_| anyhow!("{operation} did not return a response"))?;
    ensure!(
        response.status().is_success(),
        "{operation} returned HTTP {} ({})",
        response.status().as_u16(),
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            "rate limited; wait before retrying"
        } else {
            "request failed"
        }
    );
    let data: Value = response
        .json()
        .await
        .map_err(|_| anyhow!("{operation} returned an invalid response"))?;
    if data["ok"] != true {
        let reason = match data["error"].as_str() {
            Some("invalid_auth" | "not_authed" | "token_expired" | "token_revoked") => {
                "invalid or expired access token; generate a fresh configuration token or verify the app"
            }
            Some("invalid_manifest") => "invalid_manifest; inspect the offline manifest in Slack",
            Some("missing_scope" | "no_permission" | "team_access_not_granted") => {
                "missing permission; check Slack workspace installation policy"
            }
            Some("ratelimited") => "rate limited; wait before retrying",
            Some("invalid_code" | "bad_redirect_uri") => {
                "invalid OAuth code or redirect URI; check the app and proxy"
            }
            _ => "request rejected; inspect the app in Slack Your Apps",
        };
        bail!("{operation}: {reason}");
    }
    Ok(data)
}

async fn validate(
    http: &reqwest::Client,
    api: &str,
    config_token: &str,
    manifest: &Value,
) -> Result<()> {
    slack_response(
        http.post(format!("{api}/apps.manifest.validate"))
            .bearer_auth(config_token)
            .json(&json!({"manifest": manifest.to_string()})),
        "Slack manifest validation",
    )
    .await?;
    Ok(())
}

async fn create(
    http: &reqwest::Client,
    api: &str,
    config_token: &str,
    manifest: &Value,
    mut attempt: std::fs::File,
) -> Result<AppCredentials> {
    let data = slack_response(
        http.post(format!("{api}/apps.manifest.create"))
            .bearer_auth(config_token)
            .json(&json!({"manifest": manifest.to_string(), "generate_app_token": true})),
        "Slack app creation",
    )
    .await?;
    let app = id_like(&data["app_id"], "A").context("Slack returned no app ID")?;
    // Record only a noncredential ID and surface it before anything else can
    // fail. If creation is uncertain the existing marker blocks another POST.
    println!("Created Slack app {app}. If setup stops, reuse this app in Your Apps.");
    writeln!(attempt, "{app}")?;
    attempt.sync_all()?;
    AppCredentials::parse(&data, app)
}

fn install_url(
    app: &AppCredentials,
    redirect: &str,
    state: &str,
    expected_team: Option<&str>,
) -> Url {
    // Construct this from the fixed official endpoint; don't follow an arbitrary
    // authorization URL from a provider response or mix it with OpenID Connect.
    let mut url = Url::parse("https://slack.com/oauth/v2/authorize").expect("fixed Slack URL");
    url.query_pairs_mut()
        .append_pair("client_id", &app.client_id)
        .append_pair("scope", &BOT_SCOPES.join(","))
        .append_pair("redirect_uri", redirect)
        .append_pair("state", state);
    if let Some(team) = expected_team {
        url.query_pairs_mut().append_pair("team", team);
    }
    url
}

struct Grant {
    bot_token: Zeroizing<String>,
    team_id: String,
    bot_user_id: String,
}

fn parse_grant(data: &Value, app: &str, expected_team: Option<&str>) -> Result<Grant> {
    ensure!(
        data["ok"] == true && data["token_type"] == "bot",
        "Slack did not grant a bot installation"
    );
    ensure!(
        data["app_id"].as_str() == Some(app),
        "Slack returned a different app"
    );
    ensure!(
        data["is_enterprise_install"] != true,
        "Select a workspace, not an organization"
    );
    let team_id = id_like(&data["team"]["id"], "T").context("Slack returned no workspace ID")?;
    ensure!(
        expected_team.is_none_or(|team| team == team_id),
        "Slack returned a different workspace"
    );
    let bot_user_id =
        id_like(&data["bot_user_id"], "UW").context("Slack returned no bot user ID")?;
    let scope = data["scope"]
        .as_str()
        .context("Slack returned no bot scopes")?;
    let granted: std::collections::BTreeSet<_> = scope.split(',').map(str::trim).collect();
    let required: std::collections::BTreeSet<_> = BOT_SCOPES.into_iter().collect();
    ensure!(
        granted == required,
        "Slack granted different bot scopes; inspect the selected app"
    );
    let bot_token = Zeroizing::new(token(
        valid_secret(&data["access_token"], "bot token")?,
        "xoxb-",
        "bot token",
    )?);
    Ok(Grant {
        bot_token,
        team_id,
        bot_user_id,
    })
}

async fn exchange(
    http: &reqwest::Client,
    api: &str,
    app: &AppCredentials,
    redirect: &str,
    code: &str,
    expected_team: Option<&str>,
) -> Result<Grant> {
    let data = slack_response(
        http.post(format!("{api}/oauth.v2.access")).form(&[
            ("client_id", app.client_id.as_str()),
            ("client_secret", app.client_secret.as_str()),
            ("code", code),
            ("redirect_uri", redirect),
        ]),
        "Slack installation token exchange",
    )
    .await?;
    parse_grant(&data, &app.id, expected_team)
}

type CallbackResult = std::result::Result<Zeroizing<String>, ()>;

#[derive(Clone)]
struct Pending {
    state: Arc<Zeroizing<String>>,
    sender: Arc<Mutex<Option<oneshot::Sender<CallbackResult>>>>,
}

#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(pending): State<Pending>,
    query: std::result::Result<Query<Callback>, QueryRejection>,
) -> impl IntoResponse {
    let headers = [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    let Ok(Query(query)) = query else {
        return (
            StatusCode::BAD_REQUEST,
            headers,
            "Invalid Slack authorization.",
        );
    };
    // Ignore all callbacks without the exact unguessable state, without
    // consuming the pending authorization. Do not echo any callback input.
    if query.state.as_deref() != Some(pending.state.as_str()) {
        return (StatusCode::BAD_REQUEST, headers, "Invalid setup state.");
    }
    let outcome = match (query.code, query.error) {
        (Some(code), None)
            if !code.is_empty()
                && code.len() <= 4096
                && code.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            Ok(Zeroizing::new(code))
        }
        (None, Some(_)) => Err(()),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                headers,
                "Invalid Slack authorization.",
            );
        }
    };
    let Some(sender) = pending
        .sender
        .lock()
        .ok()
        .and_then(|mut sender| sender.take())
    else {
        return (
            StatusCode::GONE,
            headers,
            "This setup authorization is no longer available.",
        );
    };
    let _ = sender.send(outcome);
    (
        StatusCode::OK,
        headers,
        "Authorization received. Return to the setup terminal to finish verification.",
    )
}

struct Listener {
    socket: TcpListener,
    tls: Option<RustlsConfig>,
}

impl Listener {
    async fn bind(tls: Option<&(String, String)>) -> Result<Self> {
        let address = if tls.is_some() {
            SocketAddr::from(([0, 0, 0, 0], 443))
        } else {
            SocketAddr::from(([127, 0, 0, 1], 3000))
        };
        Self::bind_on(address, tls).await
    }

    async fn bind_on(address: SocketAddr, tls: Option<&(String, String)>) -> Result<Self> {
        let tls = match tls {
            Some((cert, key)) => {
                if rustls::crypto::CryptoProvider::get_default().is_none() {
                    #[allow(deprecated, reason = "Use the same ring provider as the host and SQLx")]
                    let _ = rustls::crypto::ring::default_provider().install_default();
                }
                Some(
                    RustlsConfig::from_pem_file(cert, key)
                        .await
                        .context("Cannot load TLS certificate or private key")?,
                )
            }
            None => None,
        };
        let socket = TcpListener::bind(address).context("Cannot bind the temporary Slack setup listener. Stop any existing Hoot service before starting fresh setup.")?;
        socket
            .set_nonblocking(true)
            .context("Cannot prepare the Slack setup listener")?;
        Ok(Self { socket, tls })
    }

    async fn authorize(
        self,
        app: &AppCredentials,
        public_url: &str,
        expected_team: Option<&str>,
        state: Zeroizing<String>,
    ) -> Result<Zeroizing<String>> {
        let state = Arc::new(state);
        let (sender, receiver) = oneshot::channel();
        let router = Router::new()
            .route("/auth/slack/install/callback", get(callback))
            .with_state(Pending {
                state: state.clone(),
                sender: Arc::new(Mutex::new(Some(sender))),
            });
        let handle = axum_server::Handle::new();
        let server_handle = handle.clone();
        let server = async move {
            if let Some(tls) = self.tls {
                axum_server::from_tcp_rustls(self.socket, tls)?
                    .handle(server_handle)
                    .serve(router.into_make_service())
                    .await
            } else {
                axum_server::from_tcp(self.socket)?
                    .handle(server_handle)
                    .serve(router.into_make_service())
                    .await
            }
        };
        tokio::pin!(server);
        let redirect = format!("{public_url}{CALLBACK}");
        let url = install_url(app, &redirect, state.as_str(), expected_team);
        println!(
            "Open this Slack installation URL in your browser, verify the workspace and click Allow:\n{url}\n"
        );
        println!("Waiting up to 10 minutes for Slack authorization...");
        let outcome = tokio::select! {
            _ = &mut server => bail!("The Slack setup listener stopped"),
            result = tokio::time::timeout(Duration::from_secs(600), receiver) => result,
            _ = tokio::signal::ctrl_c() => bail!("Slack setup cancelled"),
        };
        // Let the browser receive its confirmation, then stop serving requests.
        handle.graceful_shutdown(Some(Duration::from_secs(2)));
        let _ = tokio::time::timeout(Duration::from_secs(3), &mut server).await;
        outcome
            .context("Slack setup authorization timed out")?
            .context("Slack setup authorization was interrupted")?
            .map_err(|()| anyhow!("Slack installation was denied"))
    }
}

pub(super) struct Installed {
    pub(super) bot_token: String,
    pub(super) app_token: String,
    pub(super) client_id: String,
    pub(super) client_secret: String,
    pub(super) ids: SlackIds,
}

pub(super) async fn install(
    config_token: Zeroizing<String>,
    public_url: &str,
    tls: Option<&(String, String)>,
    expected_team: Option<&str>,
    manifest: &Value,
    marker: &Path,
) -> Result<Installed> {
    let http = client()?;
    let api = super::SLACK_API;
    let listener = Listener::bind(tls).await?;
    validate(&http, api, &config_token, manifest).await?;
    let attempt = super::create_private(marker).context("A Slack setup attempt already exists. Reconcile the app in Your Apps; do not create another.")?;
    attempt.sync_all()?;
    super::sync_parent(marker)?;
    let result = create(&http, api, &config_token, manifest, attempt).await;
    // Only app-owned runtime credentials are needed from here.
    drop(config_token);
    let app = result.context("App creation may have succeeded. Inspect Your Apps and use the manual path to recover; do not repeat creation.")?;
    let code = listener
        .authorize(&app, public_url, expected_team, Zeroizing::new(new_key()))
        .await
        .with_context(|| {
            format!(
                "Slack app {} already exists; recover it using the manual setup path",
                app.id
            )
        })?;
    let redirect = format!("{public_url}{CALLBACK}");
    finish(&http, api, app, &redirect, &code, expected_team).await
}

async fn finish(
    http: &reqwest::Client,
    api: &str,
    app: AppCredentials,
    redirect: &str,
    code: &str,
    expected_team: Option<&str>,
) -> Result<Installed> {
    let grant = exchange(http, api, &app, redirect, code, expected_team).await?;
    let ids = slack_ids(http, api, &grant.bot_token).await?;
    ensure!(
        ids.app_id == app.id
            && ids.team_id == grant.team_id
            && ids.bot_user_id == grant.bot_user_id,
        "Slack bot identity does not match the authorized installation"
    );
    // Drop the socket URL instead of ever printing or persisting it.
    let socket = slack_response(
        http.post(format!("{api}/apps.connections.open"))
            .bearer_auth(app.app_token.as_str()),
        "Slack Socket Mode verification",
    )
    .await?;
    ensure!(
        socket["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("wss://")),
        "Slack did not issue a Socket Mode URL"
    );
    Ok(Installed {
        bot_token: grant.bot_token.to_string(),
        app_token: app.app_token.to_string(),
        client_id: app.client_id,
        client_secret: app.client_secret.to_string(),
        ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, extract::Form, http::HeaderMap, routing::post};
    use std::collections::HashMap;
    use tower::ServiceExt;

    fn created() -> Value {
        json!({"ok": true, "app_id": "A123",
            "credentials": {"client_id": "123.456", "client_secret": "synthetic-secret"},
            "app_token": "xapp-synthetic", "oauth_authorize_url": "https://slack.com/oauth/v2/authorize"})
    }

    fn grant() -> Value {
        json!({"ok":true,"app_id":"A123","token_type":"bot","access_token":"xoxb-synthetic",
            "scope":BOT_SCOPES.join(","),"team":{"id":"T123"},"bot_user_id":"U123","is_enterprise_install":false})
    }

    #[test]
    fn url_is_state_bound_and_not_dashboard_oidc() {
        let app = AppCredentials::parse(&created(), "A123".into()).unwrap();
        let redirect = "https://hoot.example.com/auth/slack/install/callback";
        let url = install_url(&app, redirect, "private+state", Some("T123"));
        assert_eq!(url.origin().ascii_serialization(), "https://slack.com");
        assert_eq!(url.path(), "/oauth/v2/authorize");
        let params: HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(params.get("team").unwrap(), "T123");
        assert_eq!(params.get("state").unwrap(), "private+state");
        assert_eq!(params.get("redirect_uri").unwrap(), redirect);
        assert_eq!(params.get("scope").unwrap(), BOT_SCOPES.join(",").as_str());
        assert!(!url.as_str().contains("synthetic-secret"));
        assert!(!url.as_str().contains("xapp-synthetic"));
        assert!(!url.as_str().contains("openid"));
    }

    #[test]
    fn grant_rejects_wrong_team_app_scope_enterprise_or_user_token() {
        assert!(parse_grant(&grant(), "A123", Some("T123")).is_ok());
        assert!(parse_grant(&grant(), "A123", None).is_ok());
        assert!(parse_grant(&grant(), "A123", Some("T999")).is_err());
        assert!(parse_grant(&grant(), "A999", Some("T123")).is_err());
        for (field, value) in [
            ("scope", json!("chat:write")),
            (
                "scope",
                json!(format!("{},chat:write.public", BOT_SCOPES.join(","))),
            ),
            ("is_enterprise_install", json!(true)),
            ("access_token", json!("xoxp-not-a-bot")),
            ("token_type", json!("user")),
            ("ok", json!(false)),
        ] {
            let mut data = grant();
            data[field] = value;
            assert!(parse_grant(&data, "A123", Some("T123")).is_err(), "{field}");
        }
        let mut data = created();
        data["app_token"] = json!(null);
        assert!(AppCredentials::parse(&data, "A123".into()).is_err());
    }

    fn pending() -> (Router, oneshot::Receiver<CallbackResult>) {
        let (sender, receiver) = oneshot::channel();
        let router = Router::new()
            .route("/auth/slack/install/callback", get(callback))
            .with_state(Pending {
                state: Arc::new(Zeroizing::new("test-state".into())),
                sender: Arc::new(Mutex::new(Some(sender))),
            });
        (router, receiver)
    }

    async fn hit(router: &Router, path: &str) -> StatusCode {
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(path)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        response.status()
    }

    #[tokio::test]
    async fn callback_rejects_forgery_without_consuming_then_accepts_once() {
        let (router, mut receiver) = pending();
        assert_eq!(
            hit(&router, "/auth/slack/callback?state=test-state&code=one").await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            hit(&router, &format!("{CALLBACK}?state=wrong&code=one")).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            hit(
                &router,
                &format!("{CALLBACK}?state=test-state&state=duplicate&code=one")
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            hit(&router, &format!("{CALLBACK}?state=test-state&code=one")).await,
            StatusCode::OK
        );
        assert_eq!(receiver.await.unwrap().unwrap().as_str(), "one");
        assert_eq!(
            hit(&router, &format!("{CALLBACK}?state=test-state&code=two")).await,
            StatusCode::GONE
        );
    }

    #[tokio::test]
    async fn callback_denial_is_not_an_authorization() {
        let (router, receiver) = pending();
        assert_eq!(
            hit(
                &router,
                &format!("{CALLBACK}?state=test-state&error=access_denied")
            )
            .await,
            StatusCode::OK
        );
        assert!(receiver.await.unwrap().is_err());
    }

    fn bearer(headers: &HeaderMap, expected: &str) {
        assert_eq!(headers["authorization"].to_str().unwrap(), expected);
    }

    // Exercise real HTTP form/JSON requests, using only a local synthetic Slack
    // server. The configuration token must never be sent to runtime methods.
    fn fake_slack() -> Router {
        Router::new()
            .route("/apps.manifest.validate", post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                bearer(&headers, "Bearer temporary-config");
                let m: Value = serde_json::from_str(body["manifest"].as_str().unwrap()).unwrap();
                assert_eq!(m, super::super::manifest("https://hoot.example.com"));
                Json(json!({"ok":true}))
            }))
            .route("/apps.manifest.create", post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                bearer(&headers, "Bearer temporary-config");
                assert_eq!(body["generate_app_token"], true);
                let m: Value = serde_json::from_str(body["manifest"].as_str().unwrap()).unwrap();
                assert_eq!(m, super::super::manifest("https://hoot.example.com"));
                Json(created())
            }))
            .route("/oauth.v2.access", post(|Form(form): Form<HashMap<String,String>>| async move {
                assert_eq!(form["code"], "synthetic-code");
                assert_eq!(form["client_id"], "123.456");
                assert_eq!(form["client_secret"], "synthetic-secret");
                assert_eq!(form["redirect_uri"], "https://hoot.example.com/auth/slack/install/callback");
                Json(grant())
            }))
            .route("/auth.test", post(|headers: HeaderMap| async move {
                bearer(&headers, "Bearer xoxb-synthetic");
                Json(json!({"ok":true,"team_id":"T123","user_id":"U123","bot_id":"B123"}))
            }))
            .route("/bots.info", get(|headers: HeaderMap, Query(params): Query<HashMap<String,String>>| async move {
                bearer(&headers, "Bearer xoxb-synthetic");
                assert_eq!(params["bot"], "B123");
                Json(json!({"ok":true,"bot":{"id":"B123","user_id":"U123","deleted":false,"app_id":"A123"}}))
            }))
            .route("/apps.connections.open", post(|headers: HeaderMap| async move {
                bearer(&headers, "Bearer xapp-synthetic");
                Json(json!({"ok":true,"url":"wss://example.invalid/opaque"}))
            }))
    }

    #[tokio::test]
    async fn manifest_and_oauth_success_against_fake_slack() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, fake_slack()).await.unwrap() });
        let http = client().unwrap();
        let manifest = super::super::manifest("https://hoot.example.com");
        validate(&http, &api, "temporary-config", &manifest)
            .await
            .unwrap();
        let marker = std::env::temp_dir().join(format!("hoot-setup-test-{}", uuid::Uuid::new_v4()));
        let attempt = super::super::create_private(&marker).unwrap();
        let app = create(&http, &api, "temporary-config", &manifest, attempt)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "A123\n");
        assert!(super::super::create_private(&marker).is_err());
        let installed = finish(
            &http,
            &api,
            app,
            "https://hoot.example.com/auth/slack/install/callback",
            "synthetic-code",
            Some("T123"),
        )
        .await
        .unwrap();
        assert_eq!(installed.ids.team_id, "T123");
        assert_eq!(installed.ids.app_id, "A123");
        assert_eq!(installed.ids.bot_user_id, "U123");
        let answers = super::super::Answers {
            public_url: "https://hoot.example.com".into(),
            database_url: "postgresql://localhost/test".into(),
            tls: None,
            preview_host: None,
            bot_token: installed.bot_token,
            app_token: installed.app_token,
            client_id: installed.client_id,
            client_secret: installed.client_secret,
            ids: installed.ids,
            key: new_key(),
        };
        let env = super::super::env_file(&answers).unwrap();
        assert!(!env.contains("temporary-config"));
        assert!(!env.contains("synthetic-code"));
        assert!(!env.contains("example.invalid"));
        assert!(env.contains("SLACK_BOT_TOKEN='xoxb-synthetic'"));
        std::fs::remove_file(marker).unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn ambiguous_create_keeps_attempt_marker_and_redacts_response() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().route(
            "/apps.manifest.create",
            post(|| async { (StatusCode::BAD_GATEWAY, "secret-must-not-appear") }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let marker = std::env::temp_dir().join(format!("hoot-setup-test-{}", uuid::Uuid::new_v4()));
        let attempt = super::super::create_private(&marker).unwrap();
        let result = create(
            &client().unwrap(),
            &api,
            "temporary-config",
            &super::super::manifest("https://hoot.example.com"),
            attempt,
        )
        .await;
        let Err(error) = result else {
            panic!("creation unexpectedly succeeded")
        };
        assert!(!error.to_string().contains("secret-must-not-appear"));
        assert!(super::super::create_private(&marker).is_err());
        std::fs::remove_file(marker).unwrap();
        task.abort();
    }

    async fn live_callback(listener: Listener, scheme: &str, http: reqwest::Client) {
        let addr = listener.socket.local_addr().unwrap();
        let app = AppCredentials::parse(&created(), "A123".into()).unwrap();
        let setup = listener.authorize(
            &app,
            "https://hoot.example.com",
            Some("T123"),
            Zeroizing::new("fixture-state".into()),
        );
        let browser = async {
            let bad = http
                .get(format!(
                    "{scheme}://{addr}{CALLBACK}?state=wrong&code=wrong"
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);
            let response = http
                .get(format!(
                    "{scheme}://{addr}{CALLBACK}?state=fixture-state&code=synthetic-code"
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            assert_eq!(response.headers()["cache-control"], "no-store");
            assert_eq!(response.headers()["referrer-policy"], "no-referrer");
            assert!(!response.text().await.unwrap().contains("synthetic-code"));
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(setup, browser)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap().as_str(), "synthetic-code");
    }

    #[tokio::test]
    async fn actual_temporary_listener_behind_proxy_uses_http_loopback() {
        let listener = Listener::bind_on(SocketAddr::from(([127, 0, 0, 1], 0)), None)
            .await
            .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        live_callback(listener, "http", http).await;
    }

    #[tokio::test]
    async fn actual_temporary_listener_direct_https() {
        // Generate a disposable test-only certificate rather than storing a
        // private key in the repository. CI/build hosts provide openssl.
        let dir = std::env::temp_dir().join(format!("hoot-init-tls-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let cert = dir.join("cert.pem");
        let key = dir.join("key.pem");
        let output = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=127.0.0.1",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-addext",
                "extendedKeyUsage=serverAuth",
                "-keyout",
                key.to_str().unwrap(),
                "-out",
                cert.to_str().unwrap(),
            ])
            .output()
            .expect("openssl is needed to generate the disposable TLS test certificate");
        assert!(output.status.success(), "test certificate creation failed");
        let tls = (
            cert.to_string_lossy().into_owned(),
            key.to_string_lossy().into_owned(),
        );
        let listener = Listener::bind_on(SocketAddr::from(([127, 0, 0, 1], 0)), Some(&tls))
            .await
            .unwrap();
        let certificate = reqwest::Certificate::from_pem(&std::fs::read(&cert).unwrap()).unwrap();
        let http = reqwest::Client::builder()
            .no_proxy()
            .add_root_certificate(certificate)
            .build()
            .unwrap();
        live_callback(listener, "https", http).await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
