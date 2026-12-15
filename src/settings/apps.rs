//! Apps metadata for the generic dashboard renderer. Serves the reviewed setup
//! manifest that build.rs compiles from every `plugins/<id>/setup.ts`, so a
//! new plugin's card and setup screen need no dashboard or Rust change.
//!
//! Connection state, option discovery, connection tests, saving and
//! disconnecting are the shared settings host's (PAS-3916). Until it lands,
//! every plugin reports no connection. The request and response contract is
//! in packages/sdk/SETUP_MANIFEST.md and fixtures/setup/apps-api.json.
use super::*;
use std::sync::LazyLock;

pub(super) const MANIFEST_VERSION: u64 = 1;

/// Fail closed: a manifest in a version this host cannot read stops startup
/// in tests and is never served.
pub(super) static MANIFEST: LazyLock<Value> = LazyLock::new(|| {
    let manifest: Value =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/setup.json")))
            .expect("invalid bundled Apps setup manifest");
    assert_eq!(
        manifest["version"].as_u64(),
        Some(MANIFEST_VERSION),
        "unsupported Apps setup manifest version"
    );
    assert!(
        manifest["plugins"].is_array(),
        "Apps manifest has no plugins"
    );
    manifest
});

/// Admins and owners only. The manifest holds no secrets, but plugin
/// availability and connection state are workspace configuration.
pub(super) async fn list(State(app): State<App>, headers: HeaderMap) -> Response {
    auth::require(&app, &headers, false).await?;
    Ok(Json(json!({
        "manifest": &*MANIFEST,
        "connections": {},
    })))
}
