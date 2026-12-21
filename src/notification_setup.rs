//! Generic dashboard entry point for reviewed, host-owned notification setup.
//! A declaration selects a supported handshake and a reviewed origin, never
//! executable code, an arbitrary URL, or an existing runtime credential.
use crate::{
    ApiError, App, auth, paws_webhooks::setup, settings::setup::manifest::NotificationProtocol,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde::Deserialize;
use serde_json::Value;
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Input {
    setup_token: Zeroizing<String>,
}

pub(crate) struct Target {
    pub id: String,
    pub origin: String,
    pub revision: i64,
    protocol: NotificationProtocol,
}

pub(crate) fn routes() -> Router<App> {
    Router::new().route(
        "/api/apps/{plugin}/notifications",
        post(redeem).get(status).layer(DefaultBodyLimit::max(4096)),
    )
}

async fn target(app: &App, id: &str) -> Result<Target, ApiError> {
    let unknown = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "Notification setup is not available for this app.",
        )
    };
    let view = crate::registry::load(app, None).await?;
    let plugin = view.installed.get(id).ok_or_else(unknown)?;
    let declaration = view
        .setup
        .entry(id)
        .and_then(|entry| entry.notification_setup.as_ref())
        .ok_or_else(unknown)?;
    let reviewed = plugin.access.get(id)?;
    let reviewed_origin = match declaration.origin_operation.as_deref() {
        Some(name) => {
            let operation = reviewed.operations.get(name).ok_or_else(unknown)?;
            if operation.method != "GET"
                || operation.access != crate::broker::manifest::Access::Read
                || operation.mcp.is_some()
                || operation.graphql.is_some()
                || !operation.regions.is_empty()
            {
                return Err(unknown());
            }
            operation.origin.as_str()
        }
        None if matches!(
            reviewed.credential,
            crate::broker::manifest::Credential::OriginOnly { .. }
        ) =>
        {
            reviewed.origins.first().ok_or_else(unknown)?.as_str()
        }
        None => return Err(unknown()),
    };
    let origin = url::Url::parse(reviewed_origin).map_err(|_| unknown())?;
    if origin.scheme() != "https" || origin.origin().ascii_serialization() != reviewed_origin {
        return Err(unknown());
    }
    Ok(Target {
        id: id.to_owned(),
        origin: reviewed_origin.to_owned(),
        revision: plugin.revision,
        protocol: declaration.protocol,
    })
}

async fn status(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    auth::require(&app, &headers, false).await?;
    let target = target(&app, &plugin).await?;
    match target.protocol {
        NotificationProtocol::PawsProjectWebhookV1 => setup::status(&app, &target).await,
    }
}

async fn redeem(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Input>,
) -> Result<Json<Value>, ApiError> {
    let admin = auth::require(&app, &headers, true).await?;
    let target = target(&app, &plugin).await?;
    match target.protocol {
        NotificationProtocol::PawsProjectWebhookV1 => {
            setup::redeem(app, headers, admin, target, input.setup_token).await
        }
    }
}
