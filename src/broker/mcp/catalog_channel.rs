//! Explicit operator opt-in, independent of existing plugin grants.
use super::catalog_review::{TOOLS, Tool};
use super::catalog_runtime::{self, ChannelAccess, Scope};
use crate::{Access, ApiError, App, Job, auth, channels, policy, queue, worker};
use anyhow::{Result, ensure};
use async_trait::async_trait;
use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

const MAX_CONNECTIONS: usize = 16;
const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize, sqlx::FromRow)]
struct OptIn {
    id: Uuid,
    approval_id: Uuid,
    plugin_id: String,
    read_count: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    approval: Uuid,
    enabled: bool,
}

pub(crate) async fn list(
    State(app): State<App>,
    Path(channel): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let actor = auth::require(&app, &headers, false).await?;
    channels::check_catalog_admin_channel(&app, &actor.actor, &channel).await?;
    let rows: Vec<OptIn> = sqlx::query_as(
        "SELECT o.id,o.approval_id,a.plugin_id,a.read_count FROM mcp_catalog_channel_reads o
         JOIN mcp_tool_catalog_approvals_current() a ON a.id=o.approval_id
         JOIN channel_settings s ON (s.team_id,s.generation,s.channel)=(o.team_id,o.generation,o.channel)
         WHERE o.team_id=$1 AND o.generation=$2 AND o.channel=$3 AND s.scope_revision=o.scope_revision",
    ).bind(&app.config.team_id).bind(app.config.generation).bind(channel).fetch_all(&app.db).await?;
    Ok(Json(json!({"catalog_reads": rows})))
}

pub(crate) async fn set(
    State(app): State<App>,
    Path(channel): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let actor = auth::require(&app, &headers, true).await?;
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid MCP channel opt-in."))?;
    if change.enabled {
        channels::check_catalog_admin_channel(&app, &actor.actor, &channel).await?;
    }
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &actor).await?;
    if change.enabled {
        let saved: bool =
            sqlx::query_scalar("SELECT public.hoot_enable_mcp_catalog($1,$2,$3,$4,$5,$6)")
                .bind(&app.config.team_id)
                .bind(app.config.generation)
                .bind(&channel)
                .bind(change.approval)
                .bind(Uuid::new_v4())
                .bind(&actor.actor)
                .fetch_one(&mut *tx)
                .await?;
        if !saved {
            return Err(ApiError::bad(
                "Choose a current catalog with an unscoped channel read grant. A channel can enable up to 512 read tools, 16 connections, and 2 MiB of catalog data.",
            ));
        }
    } else {
        sqlx::query(
            "DELETE FROM mcp_catalog_channel_reads WHERE team_id=$1 AND generation=$2 AND channel=$3 AND approval_id=$4",
        ).bind(&app.config.team_id).bind(app.config.generation).bind(&channel).bind(change.approval)
            .execute(&mut *tx).await?;
    }
    let action = if change.enabled {
        "mcp_tools.channel_enabled"
    } else {
        "mcp_tools.channel_disabled"
    };
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,$3)")
        .bind(&app.config.team_id)
        .bind(&actor.actor)
        .bind(action)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"enabled": change.enabled})))
}

#[derive(sqlx::FromRow)]
struct Pinned {
    opt_in: Uuid,
    approval: Uuid,
    plugin: String,
    connection: String,
    fingerprint: String,
    endpoint: String,
    credential_revision: i64,
    read_count: i32,
    snapshot_bytes: i32,
}

pub(crate) struct LiveRun(pub(crate) Arc<(App, Job)>);

impl LiveRun {
    async fn pins(&self, opt_in: Option<Uuid>) -> Result<Vec<Pinned>> {
        let (app, job) = &*self.0;
        if job.scheduled || job.watch_parent.is_some() || job.mcp_ticket.is_some() {
            return Ok(vec![]);
        }
        Ok(sqlx::query_as(
            "SELECT opt_in,approval,plugin,connection,fingerprint,endpoint,credential_revision,
                    read_count,snapshot_bytes
             FROM public.hoot_mcp_catalog_run_inventory($1,$2,$3,$4,false)",
        )
        .bind(job.id)
        .bind(job.token)
        .bind(job.stage.as_str())
        .bind(opt_in)
        .fetch_all(&app.db)
        .await?)
    }

    pub(crate) async fn offers(&self) -> Result<Vec<(Scope, Tool)>> {
        let (app, job) = &*self.0;
        let pins = self.pins(None).await?;
        ensure!(
            pins.len() <= MAX_CONNECTIONS
                && pins.iter().map(|p| p.read_count as usize).sum::<usize>() <= TOOLS
                && pins
                    .iter()
                    .map(|p| p.snapshot_bytes as usize)
                    .sum::<usize>()
                    <= MAX_SNAPSHOT_BYTES,
            "MCP catalog exceeds channel runtime budget"
        );
        let mut tools = vec![];
        for pin in pins {
            let scope = pin.scope(job);
            if self.current(&scope).await?.is_some() {
                tools.extend(
                    catalog_runtime::descriptors(app, job, self, &scope)
                        .await?
                        .into_iter()
                        .map(|t| (scope.clone(), t)),
                );
            }
        }
        ensure!(
            tools.len() <= TOOLS,
            "MCP catalog exceeds channel runtime budget"
        );
        Ok(tools)
    }
}

impl Pinned {
    fn scope(&self, job: &Job) -> Scope {
        Scope {
            workspace: job.team_id.clone(),
            generation: job.generation,
            channel: job.channel.clone(),
            opt_in: self.opt_in,
            plugin: self.plugin.clone(),
            connection: self.connection.clone(),
            approval: self.approval,
            fingerprint: self.fingerprint.clone(),
            endpoint: self.endpoint.clone(),
        }
    }
}

#[async_trait]
impl ChannelAccess for LiveRun {
    async fn current(&self, expected: &Scope) -> Result<Option<Scope>> {
        let (app, job) = &*self.0;
        let Some(pin) = self
            .pins(Some(expected.opt_in))
            .await?
            .into_iter()
            .find(|p| p.scope(job) == *expected)
        else {
            return Ok(None);
        };
        policy::verify_audience(app, job).await?;
        let live = queue::live_workspace(app, job).await?;
        let request = policy::Request::plugin(job, &pin.plugin, Access::Read);
        let grant = live.approved().find(|g| {
            g.plugin == pin.plugin
                && g.connection == pin.connection
                && g.operation == Access::Read
                && g.revision == pin.credential_revision
                && g.resource == json!({})
        });
        let Some(grant) = grant else { return Ok(None) };
        if !policy::allow(app, &live, &request, &app.db).await? {
            return Ok(None);
        }
        worker::current_connection(app, &live, grant).await?;
        let url = url::Url::parse(&pin.endpoint)?;
        if !channels::network_allowed(
            app,
            &job.team_id,
            job.generation,
            &job.channel,
            &url.origin().ascii_serialization(),
        )
        .await?
        {
            return Ok(None);
        }
        Ok(Some(pin.scope(job)))
    }
}

pub(crate) async fn record_read(app: &App, job: &Job, scope: &Scope) -> Result<()> {
    let saved: bool = sqlx::query_scalar("SELECT public.hoot_record_mcp_catalog_read($1,$2,$3)")
        .bind(job.id)
        .bind(job.token)
        .bind(scope.opt_in)
        .fetch_one(&app.db)
        .await?;
    ensure!(saved, "MCP read lost its current run opt-in");
    Ok(())
}

pub(crate) async fn check_delivery(app: &App, job: &Job) -> Result<()> {
    let used: Option<Vec<Uuid>> =
        sqlx::query_scalar("SELECT public.hoot_mcp_catalog_delivery_reads($1,$2,$3)")
            .bind(job.id)
            .bind(job.token)
            .bind(job.stage.as_str())
            .fetch_one(&app.db)
            .await?;
    let used = used.ok_or_else(|| anyhow::anyhow!("MCP receipt lost its current run lease"))?;
    if used.is_empty() {
        return Ok(());
    }
    let run = LiveRun(Arc::new((app.clone(), job.clone())));
    ensure!(
        used.len() <= MAX_CONNECTIONS,
        "MCP receipt exceeds channel runtime budget"
    );
    for id in used {
        let pin = run
            .pins(Some(id))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("MCP catalog delivery opt-in revoked"))?;
        ensure!(
            run.current(&pin.scope(job)).await?.is_some(),
            "MCP catalog delivery no longer authorized"
        );
    }
    Ok(())
}
