//! Review-only Apps routes for one saved, admin-reviewed MCP connection.
//! Capability discovery here cannot grant tools or load remote instructions.
use super::{Body, Error, Response, manifest::AuthKind, parse, store, who};
use crate::broker::mcp::{
    catalog_review, skill_host,
    skill_review::{Installation, Review, uri_name},
};
use crate::{ApiError, App, auth, broker::Guard as _, mcp_skill_store as skills};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    schema_revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    schema_revision: String,
    uri: String,
}

#[derive(Clone, PartialEq)]
struct Saved {
    installation: Installation,
    digest: String,
    schema: String,
    settings_revision: i64,
    credential_revision: i64,
}

struct Guard {
    app: App,
    saved: Saved,
    actor: Arc<auth::Session>,
}

impl Guard {
    async fn current(app: &App, plugin: &str, expected_schema: &str) -> Result<Saved> {
        let row: (i64, String, i64, i64, String, String) = sqlx::query_as(
            "SELECT i.revision,i.digest,s.revision,c.revision,s.schema_revision,s.auth_choice
             FROM plugin_installations i JOIN workspace w USING(team_id)
             JOIN plugin_settings s USING(team_id,plugin_id)
             JOIN LATERAL (
                 SELECT min(p.revision) AS revision FROM plugin_credentials p
                 WHERE p.team_id=s.team_id AND p.plugin_id=s.plugin_id AND p.connection_id=s.connection_id
                 HAVING min(p.revision)=max(p.revision)
             ) c ON true
             WHERE i.team_id=$1 AND w.generation=$2 AND i.plugin_id=$3 AND i.state='enabled'
             AND s.connection_id='shared' AND s.auth_choice IS NOT NULL",
        ).bind(&app.config.team_id).bind(app.config.generation).bind(plugin)
            .fetch_one(&app.db).await?;
        ensure!(
            row.4 == expected_schema && row.5 == plugin,
            "saved MCP connection changed"
        );
        Ok(Saved {
            installation: Installation {
                workspace: app.config.team_id.clone(),
                generation: app.config.generation,
                plugin: plugin.into(),
                connection: "shared".into(),
                revision: row.0,
            },
            digest: row.1,
            settings_revision: row.2,
            credential_revision: row.3,
            schema: row.4,
        })
    }
}

#[async_trait::async_trait]
impl crate::broker::Guard for Guard {
    async fn check(&self) -> Result<()> {
        let mut tx = self.app.db.begin().await?;
        auth::check_write(&mut tx, &self.actor)
            .await
            .map_err(|_| anyhow::anyhow!("MCP review is no longer authorized"))?;
        tx.commit().await?;
        let actual = Self::current(
            &self.app,
            &self.saved.installation.plugin,
            &self.saved.schema,
        )
        .await?;
        ensure!(self.saved == actual, "MCP installation changed");
        Ok(())
    }
}

pub(super) async fn annotate(app: &App, response: &mut Value) -> Result<(), ApiError> {
    let Some(entries) = response["plugins"].as_array_mut() else {
        return Ok(());
    };
    let view = crate::registry::load(app, None).await?;
    for entry in entries {
        let id = entry["setup"]["id"].as_str().unwrap_or_default();
        if let Some(installed) = view.installed.get(id)
            && skill_host::available(&installed.access, id)
            && view
                .setup
                .entry(id)
                .and_then(|setup| setup.choice(id))
                .is_some_and(|auth| auth.kind == AuthKind::ApiKey)
        {
            entry["mcp_skill_preview"] = json!(true);
            entry["mcp_tool_preview"] = json!(true);
        }
    }
    Ok(())
}

async fn transport(
    app: &App,
    actor: Arc<auth::Session>,
    plugin: &str,
    revision: &str,
) -> Result<(skill_host::Client, Saved)> {
    let found = crate::registry::load(app, None).await?;
    let installed = found.installed.get(plugin).context("inactive MCP plugin")?;
    let entry = found.setup.entry(plugin).context("invalid MCP settings")?;
    ensure!(
        entry.revision == revision
            && entry
                .choice(plugin)
                .is_some_and(|auth| auth.kind == AuthKind::ApiKey),
        "MCP settings changed"
    );
    let saved = Guard::current(app, plugin, revision).await?;
    ensure!(
        installed.revision == saved.installation.revision && installed.digest == saved.digest,
        "MCP installation changed"
    );
    let broker = installed.broker(app, plugin, None).guarded(Guard {
        app: app.clone(),
        saved: saved.clone(),
        actor,
    });
    #[cfg(test)]
    let broker = match &app.setup.endpoint {
        Some(endpoint) => broker.with_rewrite(endpoint),
        None => broker,
    };
    let client = skill_host::Client::new(broker, plugin.into()).await?;
    Ok((client, saved))
}

async fn open(
    app: &App,
    actor: Arc<auth::Session>,
    plugin: &str,
    revision: &str,
) -> Result<(Review<skill_host::Client>, Saved)> {
    let (client, saved) = transport(app, actor, plugin, revision).await?;
    Ok((
        Review::negotiate(client, saved.installation.clone()).await?,
        saved,
    ))
}

pub(super) async fn catalog(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<List>,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError> {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    let catalog = tokio::time::timeout(Duration::from_secs(10), async {
        let (client, pin) =
            transport(&app, actor.clone(), &plugin, &request.schema_revision).await?;
        let items = catalog_review::list(client).await?;
        let fingerprint = catalog_review::fingerprint(
            &items,
            &json!({
                "installation": pin.installation,
                "bundle": pin.digest,
                "setup": pin.schema,
                "settings_revision": pin.settings_revision,
                "credential_revision": pin.credential_revision,
            }),
        )?;
        Guard {
            app: app.clone(),
            saved: pin,
            actor,
        }
        .check()
        .await?;
        Ok::<_, anyhow::Error>(json!({"tools": items, "fingerprint": fingerprint}))
    })
    .await
    .map_err(|_| Error::Unavailable)?
    .map_err(|_| Error::Unavailable)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(catalog)))
}

async fn read_allowed(app: &App, headers: &HeaderMap) -> Result<Arc<auth::Session>, ApiError> {
    use store::Store;
    let session = auth::require(app, headers, true).await?;
    if !store::Pg(app.clone()).allow_read(&who(&session)).await? {
        return Err(Error::Limited.into());
    }
    Ok(Arc::new(session))
}

pub(super) async fn list(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<List>,
) -> Response {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    let skills = tokio::time::timeout(Duration::from_secs(10), async {
        open(&app, actor, &plugin, &request.schema_revision)
            .await?
            .0
            .list()
            .await
    })
    .await
    .map_err(|_| Error::Unavailable)?
    .map_err(|_| Error::Unavailable)?;
    auth::require(&app, &headers, true).await?;
    Ok(Json(json!({"skills": skills})))
}

pub(super) async fn preview(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Preview>,
) -> Response {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    if uri_name(&request.uri).is_none() {
        return Err(ApiError::bad("Invalid MCP skill URI."));
    }
    let (proposal, pin) = tokio::time::timeout(Duration::from_secs(10), async {
        let (mut review, pin) = open(&app, actor, &plugin, &request.schema_revision).await?;
        Ok::<_, anyhow::Error>((
            review.preview(&request.uri, &[], &BTreeMap::new()).await?,
            pin,
        ))
    })
    .await
    .map_err(|_| Error::Unavailable)?
    .map_err(|_| Error::Unavailable)?;
    let actor = auth::require(&app, &headers, true).await?;
    let tools = crate::registry::load(&app, None)
        .await?
        .tools
        .mcp_skill_tools(&plugin);
    let receipt = skills::draft(
        &app,
        &actor,
        &proposal,
        skills::Pin {
            bundle: &pin.digest,
            setup: &pin.schema,
            settings_revision: pin.settings_revision,
            credential_revision: pin.credential_revision,
        },
    )
    .await?;
    Ok(Json(
        json!({"preview": proposal, "receipt": receipt, "read_tools": tools}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approve {
    receipt: Uuid,
    sha256: String,
    read_tool: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Revoke {
    id: Uuid,
}

pub(super) async fn approved(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
) -> Response {
    auth::require(&app, &headers, false).await?;
    Ok(Json(
        json!({"approved": skills::approved(&app, Some(&plugin)).await?}),
    ))
}

pub(super) async fn approve(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Approve>,
) -> Response {
    let actor = read_allowed(&app, &headers).await?;
    let request = parse(body)?;
    if request.sha256.len() != 64
        || !request
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ApiError::bad("Invalid MCP skill digest."));
    }
    let found = crate::registry::load(&app, None).await?;
    let tool = found
        .tools
        .mcp_skill_tools(&plugin)
        .into_iter()
        .find(|tool| tool.name == request.read_tool)
        .ok_or_else(|| ApiError::bad("Choose an existing reviewed MCP read tool."))?;
    skills::approve(
        &app,
        &actor,
        &plugin,
        request.receipt,
        &request.sha256,
        &tool,
    )
    .await?;
    Ok(Json(
        json!({"approved": skills::approved(&app, Some(&plugin)).await?}),
    ))
}

pub(super) async fn revoke(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Revoke>,
) -> Response {
    let actor = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    skills::revoke(&app, &actor, &plugin, request.id).await?;
    Ok(Json(
        json!({"approved": skills::approved(&app, Some(&plugin)).await?}),
    ))
}
