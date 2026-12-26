//! The per-channel "Sandbox" permission as the dashboard reads and changes it.
//!
//! The rule itself lives in [`crate::sandbox::policy`]: the permission is off
//! for every channel until a Hoot admin turns it on, each saved change raises
//! its own revision, and the change and its audit rows commit together. This
//! module only reads that state for the channel's Tools & access tab, adds
//! whether this host can run sandboxes at all, and maps the policy's answers
//! to HTTP. Quick Checks, Mockups, repository reads and plugin grants are not
//! read here, so none of them can turn the sandbox on.
use super::*;
use crate::sandbox::{
    policy::{self, ChangeError, Editor, Refused},
    qemu,
};
use std::path::Path as FilePath;

/// Whether this host can start a sandbox. A fixed word, safe to show:
/// `ready`, `missing` when the host has no KVM device, or `unusable` when
/// the device exists but this service cannot use it.
fn host() -> &'static str {
    kvm_status(FilePath::new(qemu::KVM_DEVICE))
}

fn kvm_status(device: &FilePath) -> &'static str {
    if !device.exists() {
        "missing"
    } else if qemu::require_kvm(device).is_err() {
        "unusable"
    } else {
        "ready"
    }
}

fn dto(setting: policy::Setting, host: &str) -> Value {
    json!({
        "enabled": setting.enabled,
        "revision": setting.revision,
        // Only an empty scratch workspace for now. A request for a repository
        // is refused, never turned into scratch.
        "mode": "scratch",
        "repository": false,
        // Whether this host can start a sandbox. Without KVM nothing starts,
        // whatever is saved here, and ordinary replies and reads still work.
        "host": host,
        "available": host == "ready",
    })
}

/// The permission as the channel's Tools & access tab shows it. An unknown
/// channel reads as off.
pub(super) async fn state(
    app: &App,
    channel: &str,
    network: &ChannelNetworkSnapshot,
) -> Result<Value, ApiError> {
    let setting = network.sandbox;
    let mut response = dto(setting, host());
    response["previews"] =
        json!(crate::sandbox::preview::enabled(app, channel, setting.revision).await?);
    response["previewsAvailable"] = json!(app.previews.configured());
    response["outbound"] = json!(setting.enabled && network.outbound);
    response["outboundOrigins"] = json!(network.outbound_origins());
    response["network"] =
        json!({"workspace":network.workspace_revision,"channel":network.channel_revision});
    Ok(response)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Save {
    enabled: bool,
    revision: i64,
    previews: Option<bool>,
    outbound: Option<bool>,
    network: Option<policy::NetworkRevision>,
}

/// Turn the channel's sandbox on or off against the revision the admin saw.
/// Members are refused, and the refusal is audited by the policy.
pub(super) async fn save(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Save>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let (actor, admin) = member(&app, &headers, true).await?;
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid sandbox request."))?;
    if admin {
        load_channel(&app, &id).await?.ok_or_else(forbidden)?;
    }
    policy::change_features(
        &app.db,
        &app.config.team_id,
        app.config.generation,
        &id,
        Editor {
            actor: &actor,
            admin,
        },
        policy::Change {
            enabled: change.enabled,
            revision: change.revision,
        },
        policy::Features {
            previews: change.previews,
            outbound: change.outbound,
            network: change.network,
        },
    )
    .await
    .map_err(|error| match error {
        ChangeError::Refused(Refused::NotAdmin) => ApiError::new(
            StatusCode::FORBIDDEN,
            "Only a Hoot admin can manage the sandbox.",
        ),
        ChangeError::Refused(Refused::Conflict) => ApiError::new(
            StatusCode::CONFLICT,
            "The sandbox setting changed. Reload and try again.",
        ),
        ChangeError::Db(error) => error.into(),
    })?;
    let network = channel_network_snapshot(&app, &id).await?;
    Ok(Json(state(&app, &id, &network).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_without_a_kvm_device_cannot_run_sandboxes() {
        let missing = FilePath::new("/nonexistent/hoot-test/kvm");
        assert_eq!(kvm_status(missing), "missing");
        // A file that is not a KVM device is never ready.
        let file = std::env::temp_dir().join(format!("hoot-not-kvm-{}", Uuid::new_v4()));
        std::fs::write(&file, b"").unwrap();
        assert_eq!(kvm_status(&file), "unusable");
        std::fs::remove_file(&file).unwrap();

        let state = dto(policy::Setting::default(), kvm_status(missing));
        assert_eq!(state["enabled"], false);
        assert_eq!(state["revision"], 0);
        assert_eq!(state["mode"], "scratch");
        assert_eq!(state["repository"], false);
        assert_eq!(state["host"], "missing");
        assert_eq!(state["available"], false);
        assert_eq!(dto(policy::Setting::default(), "ready")["available"], true);
    }

    #[test]
    fn sandbox_scope_is_the_intersection_of_public_https_origins() {
        let mut network = ChannelNetworkSnapshot {
            workspace_revision: 1,
            workspace_origins: BTreeSet::new(),
            channel_revision: 1,
            channel_origins: BTreeSet::new(),
            block_all: false,
            active: true,
            sandbox: policy::Setting::default(),
            outbound: false,
        };
        assert_eq!(network.outbound_origins(), None);
        let npm = "https://registry.npmjs.org".to_owned();
        network.channel_origins = BTreeSet::from([
            npm.clone(),
            "https://pypi.org".into(),
            "https://example.com:8443".into(),
            "https://127.0.0.1".into(),
        ]);
        assert_eq!(
            network.outbound_origins(),
            Some(BTreeSet::from([npm.clone(), "https://pypi.org".into()]))
        );
        network.workspace_origins = BTreeSet::from([npm.clone(), "https://crates.io".into()]);
        assert_eq!(network.outbound_origins(), Some(BTreeSet::from([npm])));
        network.block_all = true;
        assert_eq!(network.outbound_origins(), Some(BTreeSet::new()));
    }
}
