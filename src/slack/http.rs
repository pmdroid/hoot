use super::ingress::{BUDGET, dispatch};
use crate::{App, config::SlackTransport};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use tokio::time::{Instant, timeout};

fn verified(headers: &HeaderMap, secret: &str, body: &[u8]) -> Option<()> {
    let timestamp = headers.get("x-slack-request-timestamp")?.to_str().ok()?;
    if !timestamp.bytes().all(|b| b.is_ascii_digit())
        || chrono::Utc::now()
            .timestamp()
            .abs_diff(timestamp.parse().ok()?)
            > 300
    {
        return None;
    }
    let hex = headers
        .get("x-slack-signature")?
        .as_bytes()
        .strip_prefix(b"v0=")?;
    if hex.len() != 64 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut tag = [0; 32];
    for (byte, pair) in tag.iter_mut().zip(hex.as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(b"v0:");
    mac.update(timestamp.as_bytes());
    mac.update(b":");
    mac.update(body);
    mac.verify_slice(&tag).ok()
}

pub(crate) async fn events(State(app): State<App>, request: Request) -> Response {
    receive(app, request, false).await
}

pub(crate) async fn interactions(State(app): State<App>, request: Request) -> Response {
    receive(app, request, true).await
}

async fn receive(app: App, request: Request, interactive: bool) -> Response {
    let started = Instant::now();
    let result = timeout(BUDGET, accept(&app, request, interactive))
        .await
        .unwrap_or(Err(StatusCode::SERVICE_UNAVAILABLE));
    let (response, event_ref) = match result {
        Ok((body, id)) => (body.into_response(), id),
        Err(status) => (status.into_response(), None),
    };
    tracing::info!(
        event = "slack.ack",
        transport = "http",
        event_ref,
        status = response.status().as_u16(),
        elapsed_ms = crate::telemetry::ms(started.elapsed())
    );
    response
}

async fn accept(
    app: &App,
    request: Request,
    interactive: bool,
) -> Result<(String, Option<String>), StatusCode> {
    let SlackTransport::Http(secret) = &app.config.transport else {
        return Err(StatusCode::NOT_FOUND);
    };
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    verified(&parts.headers, secret, &body).ok_or(StatusCode::UNAUTHORIZED)?;
    let bad = StatusCode::BAD_REQUEST;
    let payload: Value = if interactive {
        let mut values = url::form_urlencoded::parse(&body).filter(|(k, _)| k == "payload");
        let (_, value) = values.next().ok_or(bad)?;
        if values.next().is_some() {
            return Err(bad);
        }
        serde_json::from_str(&value).map_err(|_| bad)?
    } else {
        serde_json::from_slice(&body).map_err(|_| bad)?
    };
    if payload
        .get("team_id")
        .is_some_and(|id| id != &app.config.team_id)
        || payload
            .get("api_app_id")
            .is_some_and(|id| id != &app.config.app_id)
        || payload
            .pointer("/team/id")
            .is_some_and(|id| id != &app.config.team_id)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    match (interactive, payload["type"].as_str()) {
        (false, Some("url_verification")) => {
            Ok((payload["challenge"].as_str().ok_or(bad)?.to_owned(), None))
        }
        (false, Some("event_callback")) | (true, Some("block_actions")) => {
            let event_ref = dispatch(app, &payload)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            Ok((String::new(), event_ref))
        }
        _ => Err(bad),
    }
}
