//! Host-only bridge from provider-confirmed personal delegation to signed notifications.
//! Never expose it as a route, SDK capability, plugin method, or model tool.
use super::setup;
use crate::App;
use anyhow::{Result, ensure};
use uuid::Uuid;

pub(crate) struct LinearOrigin<'a> {
    pub binding: &'a LinearOriginBinding,
    pub paws_workspace: &'a str,
    pub paws_project: Uuid,
    pub issue: Uuid,
    pub issue_identifier: &'a str,
    pub linear_user: Uuid,
    pub linear_organization: Uuid,
    pub actor: &'a str,
    pub channel: &'a str,
    pub thread_ts: &'a str,
    pub scope_revision: i64,
    pub connection_id: &'a str,
    pub connection_revision: i64,
    pub plugin_revision: i64,
    pub grant_resource: &'a serde_json::Value,
    pub personal_connection_revision: i64,
    pub personal_grant_generation: i64,
}

#[derive(PartialEq, Eq)]
pub(crate) struct LinearOriginBinding {
    id: Uuid,
    revision: i64,
    scope: String,
    workspace: String,
    project: Uuid,
}

impl LinearOriginBinding {
    pub(crate) fn pin_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"hoot-linear-origin-pin/v1");
        hash.update(self.id.as_bytes());
        hash.update(self.revision.to_be_bytes());
        hash.update(self.scope.as_bytes());
        hash.update(self.project.as_bytes());
        hash.finalize().into()
    }
}

pub(crate) async fn require_origin_binding(
    app: &App,
    id: Uuid,
    workspace: &str,
    project: Uuid,
) -> Result<LinearOriginBinding> {
    let binding = setup::current_binding(app, id).await?;
    ensure!(
        binding.settings.workspace == workspace
            && binding
                .settings
                .project
                .as_ref()
                .is_none_or(|value| value == &project.to_string()),
        "notification binding does not cover the reviewed workspace and project"
    );
    Ok(LinearOriginBinding {
        id,
        revision: binding.revision,
        scope: binding.settings.scope_tag(),
        workspace: workspace.to_owned(),
        project,
    })
}

pub(crate) async fn record_linear_origin(app: &App, origin: LinearOrigin<'_>) -> Result<()> {
    let pinned = origin.binding;
    let binding = setup::current_binding(app, pinned.id).await?;
    ensure!(
        pinned.workspace == origin.paws_workspace
            && pinned.project == origin.paws_project
            && binding.settings.workspace == origin.paws_workspace
            && binding.revision == pinned.revision
            && binding.settings.scope_tag() == pinned.scope,
        "notification binding changed"
    );
    let cfg = &app.config;
    let result = sqlx::query(include_str!("record_linear_origin.sql"))
        .bind(&cfg.team_id)
        .bind(cfg.generation)
        .bind(&binding.settings.subscription)
        .bind(origin.paws_workspace)
        .bind(origin.actor)
        .bind(origin.channel)
        .bind(origin.thread_ts)
        .bind(origin.scope_revision)
        .bind(origin.connection_id)
        .bind(origin.connection_revision)
        .bind(origin.plugin_revision)
        .bind(origin.grant_resource)
        .bind(origin.personal_grant_generation)
        .bind(pinned.id)
        .bind(origin.paws_project.to_string())
        .bind(origin.issue)
        .bind(origin.linear_user)
        .bind(origin.linear_organization)
        .bind(binding.revision)
        .bind(binding.settings.scope_tag())
        .bind(origin.issue_identifier)
        .bind(origin.personal_connection_revision)
        .execute(&app.db)
        .await?;
    ensure!(
        result.rows_affected() == 1,
        "notification origin changed or inaccessible"
    );
    Ok(())
}
