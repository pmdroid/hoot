use crate::{App, auth, settings};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};

#[derive(Debug, Clone)]
pub struct ApiError(
    StatusCode,
    &'static str,
    &'static str,
    &'static str,
    Option<String>,
);
impl ApiError {
    pub fn new(status: StatusCode, message: &'static str) -> Self {
        Self(status, message, "dashboard_api", "internal_error", None)
    }
    pub fn bad(message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "You do not have permission for this action.",
        )
    }
    pub fn status(&self) -> StatusCode {
        self.0
    }
    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Hoot could not complete that request.",
        )
    }
    pub(crate) fn database(error: &sqlx::Error) -> Self {
        let mut response = Self::internal();
        (response.3, response.4) = crate::telemetry::database(error);
        response
    }

    pub(crate) fn native_mcp_preview(mut self) -> Self {
        self.2 = "native_mcp_preview";
        self
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}

impl std::error::Error for ApiError {}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        match error.downcast::<ApiError>() {
            Ok(error) if error.status().is_server_error() => error,
            Ok(_) => Self::internal(),
            Err(error) => error
                .chain()
                .find_map(|cause| cause.downcast_ref::<sqlx::Error>())
                .map_or_else(Self::internal, Self::database),
        }
    }
}
impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        Self::database(&error)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            tracing::warn!(
                parent: None,
                event = "dashboard.api_error",
                operation = self.2,
                reason = self.3,
                code = self.4.as_deref(),
                "Dashboard request failed"
            );
        }
        (self.0, Json(serde_json::json!({"error":self.1}))).into_response()
    }
}

/// Browsers that reached the dashboard over HTTPS keep using HTTPS for this
/// host for a year. `includeSubDomains` and `preload` are left out on purpose:
/// they bind the operator's other hosts, which is the operator's decision to
/// make at their proxy.
const HSTS: &str = "max-age=31536000";

/// The response headers every dashboard answer carries. `https` says whether
/// browsers reach Hoot over HTTPS, which the configured public URL decides:
/// Hoot either terminates TLS itself or sits on loopback behind an HTTPS proxy.
fn harden(headers: &mut HeaderMap, https: bool) {
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static(
        "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"));
    if https {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static(HSTS),
        );
    }
}

async fn secure(State(app): State<App>, request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    harden(
        response.headers_mut(),
        app.config.public_url.starts_with("https://"),
    );
    response
}

#[test]
fn https_origins_ask_browsers_to_stay_on_https() {
    let mut headers = HeaderMap::new();
    harden(&mut headers, true);
    // One year for this host only: no includeSubDomains, no preload.
    assert_eq!(
        headers[header::STRICT_TRANSPORT_SECURITY],
        "max-age=31536000"
    );
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let mut headers = HeaderMap::new();
    harden(&mut headers, false);
    assert!(!headers.contains_key(header::STRICT_TRANSPORT_SECURITY));
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
}

async fn asset(Path(name): Path<String>) -> Response {
    macro_rules! serve {
        ($mime:literal,$name:literal) => {
            (
                [(header::CONTENT_TYPE, $mime)],
                include_bytes!(concat!("../assets/", $name)).as_slice(),
            )
                .into_response()
        };
    }
    match name.as_str() {
        "app.js" => (
            [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
            include_bytes!(concat!(env!("OUT_DIR"), "/app.js")).as_slice(),
        )
            .into_response(),
        "style.css" => serve!("text/css; charset=utf-8", "style.css"),
        "inter-latin.woff2" => serve!("font/woff2", "inter-latin.woff2"),
        "inter-LICENSE.txt" => serve!("text/plain; charset=utf-8", "inter-LICENSE.txt"),
        "owl.png" => serve!("image/png", "owl.png"),
        "portrait.png" => serve!("image/png", "portrait.png"),
        "forest.png" => serve!("image/png", "forest.png"),
        "slack.png" => serve!("image/png", "slack.png"),
        "openrouter.png" => serve!("image/png", "openrouter.png"),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

// These static pages include only setup instructions, so they are also
// available to an operator who has yet to configure Slack sign-in.
async fn guide(Path(name): Path<String>) -> Response {
    let page = match name.as_str() {
        "installation" => include_str!(concat!(env!("OUT_DIR"), "/installation.html")),
        "slack" => include_str!(concat!(env!("OUT_DIR"), "/slack.html")),
        "recall" => include_str!(concat!(env!("OUT_DIR"), "/recall.html")),
        "openrouter" => include_str!(concat!(env!("OUT_DIR"), "/openrouter.html")),
        // Linear is a native MCP connection now, with no bundled plugin to
        // register its guide.
        "linear" => include_str!(concat!(env!("OUT_DIR"), "/linear.html")),
        // Datadog connects as a native MCP server, not a bundled plugin.
        "datadog" => include_str!(concat!(env!("OUT_DIR"), "/datadog.html")),
        "sentry" => include_str!(concat!(env!("OUT_DIR"), "/sentry.html")),
        "github" => include_str!(concat!(env!("OUT_DIR"), "/github.html")),
        _ => {
            const GUIDES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/guides.rs"));
            let Some((_, page)) = GUIDES.iter().find(|(id, _)| *id == name) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            *page
        }
    };
    Html(page).into_response()
}

pub fn router(app: App) -> Router {
    let mut router = Router::new();
    if matches!(app.config.transport, crate::config::SlackTransport::Http(_)) {
        use crate::slack::http;
        use axum::routing::post;
        router = router
            .route("/slack/events", post(http::events))
            .route("/slack/interactions", post(http::interactions));
    }
    router
        .route(
            "/",
            get(|| async { Html(include_str!("../assets/index.html")) }),
        )
        .route("/assets/{name}", get(asset))
        .route(
            "/docs",
            get(|| async { Redirect::to("/docs/installation") }),
        )
        .route("/docs/{name}", get(guide))
        .merge(auth::routes())
        .merge(crate::notification_setup::routes())
        .merge(crate::paws_webhooks::routes())
        .merge(crate::github_webhooks::routes())
        .merge(crate::notes::dashboard::routes())
        .merge(crate::custom_skills::routes())
        .merge(settings::routes())
        .merge(crate::channels::routes())
        .merge(settings::setup::routes())
        .merge(crate::registry::dashboard::routes())
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), auth::gate))
        .layer(middleware::from_fn_with_state(app.clone(), secure))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            crate::sandbox::preview::route,
        ))
        .with_state(app)
}
