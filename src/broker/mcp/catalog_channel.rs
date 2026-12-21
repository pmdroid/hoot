//! Explicit operator opt-in, independent of existing plugin grants.
use super::catalog_review::Tool;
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

const LIMIT: usize = 32;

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
        sqlx::query(
            "DELETE FROM mcp_catalog_channel_reads o USING channel_settings s
            WHERE (o.team_id,o.generation,o.channel)=(s.team_id,s.generation,s.channel)
              AND o.team_id=$1 AND o.generation=$2 AND o.channel=$3 AND o.approval_id=$4
              AND o.scope_revision<>s.scope_revision",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&channel)
        .bind(change.approval)
        .execute(&mut *tx)
        .await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(a.read_count),0) FROM mcp_catalog_channel_reads o
             JOIN mcp_tool_catalog_approvals_current() a ON a.id=o.approval_id
             JOIN channel_settings s ON (s.team_id,s.generation,s.channel)=(o.team_id,o.generation,o.channel)
             WHERE o.team_id=$1 AND o.generation=$2 AND o.channel=$3
               AND s.scope_revision=o.scope_revision AND a.id<>$4",
        ).bind(&app.config.team_id).bind(app.config.generation).bind(&channel).bind(change.approval)
            .fetch_one(&mut *tx).await?;
        let saved = sqlx::query(
            "INSERT INTO mcp_catalog_channel_reads (id,team_id,generation,channel,scope_revision,approval_id,actor)
             SELECT $1,s.team_id,s.generation,s.channel,s.scope_revision,a.id,$2
             FROM channel_settings s JOIN workspace w USING(team_id,generation)
             JOIN mcp_tool_catalog_approvals_current() a
               ON a.team_id=s.team_id AND a.generation=s.generation AND a.id=$3
             WHERE s.team_id=$4 AND s.generation=$5 AND s.channel=$6 AND s.active AND w.active
               AND a.read_count BETWEEN 1 AND $7
               AND EXISTS(SELECT FROM channel_grants g
                 WHERE g.team_id=s.team_id AND g.generation=s.generation AND g.channel=s.channel
                 AND g.scope_revision=s.scope_revision AND g.plugin_id=a.plugin_id
                 AND g.connection_id='shared' AND g.operation='read' AND g.resource='{}'::jsonb
                 AND g.connection_revision=a.credential_revision AND g.approved)
             ON CONFLICT(team_id,generation,channel,approval_id) DO NOTHING",
        ).bind(Uuid::new_v4()).bind(&actor.actor).bind(change.approval)
            .bind(&app.config.team_id).bind(app.config.generation).bind(&channel)
            .bind((LIMIT as i64 - count).max(0) as i32).execute(&mut *tx).await?;
        if saved.rows_affected() != 1 {
            return Err(ApiError::bad(
                "Choose a current read catalog and a channel with a normal unscoped read grant, within the 32-tool pilot limit.",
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
}

pub(crate) struct LiveRun(pub(crate) Arc<(App, Job)>);

impl LiveRun {
    async fn pins(&self) -> Result<Vec<Pinned>> {
        let (app, job) = &*self.0;
        if job.scheduled || job.watch_parent.is_some() || job.mcp_ticket.is_some() {
            return Ok(vec![]);
        }
        Ok(sqlx::query_as(
            "SELECT o.id AS opt_in,a.id AS approval,a.plugin_id AS plugin,a.connection_id AS connection,
                    a.fingerprint,a.endpoint,a.credential_revision
             FROM mcp_catalog_run_reads p JOIN mcp_catalog_channel_reads o ON o.id=p.opt_in_id
             JOIN mcp_tool_catalog_approvals_current() a ON a.id=o.approval_id
             WHERE p.run_id=$1 AND o.team_id=$2 AND o.generation=$3 AND o.channel=$4
               AND o.scope_revision=$5 ORDER BY a.plugin_id LIMIT 33",
        ).bind(job.id).bind(&job.team_id).bind(job.generation).bind(&job.channel).bind(job.scope_revision)
            .fetch_all(&app.db).await?)
    }

    pub(crate) async fn offers(&self) -> Result<Vec<(Scope, Tool)>> {
        let (app, job) = &*self.0;
        let mut tools = vec![];
        for pin in self.pins().await? {
            let scope = pin.scope(job);
            if self.current(&scope).await?.is_some() {
                tools.extend(
                    catalog_runtime::descriptors(app, self, &scope)
                        .await?
                        .into_iter()
                        .map(|t| (scope.clone(), t)),
                );
            }
        }
        ensure!(
            tools.len() <= LIMIT,
            "MCP catalog exceeds channel pilot limit"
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
            .pins()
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
    let saved = sqlx::query(
        "INSERT INTO mcp_catalog_delivery_reads(run_id,opt_in_id)
         SELECT r.id,p.opt_in_id FROM queue_runs r JOIN mcp_catalog_run_reads p ON p.run_id=r.id
         WHERE r.id=$1 AND r.token=$2 AND p.opt_in_id=$3 AND r.stage='read'
           AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
         ON CONFLICT(run_id,opt_in_id) DO UPDATE SET opt_in_id=excluded.opt_in_id",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(scope.opt_in)
    .execute(&app.db)
    .await?;
    ensure!(
        saved.rows_affected() == 1,
        "MCP read lost its current run opt-in"
    );
    Ok(())
}

pub(crate) async fn check_delivery(app: &App, job: &Job) -> Result<()> {
    let used: Vec<Uuid> =
        sqlx::query_scalar("SELECT opt_in_id FROM mcp_catalog_delivery_reads WHERE run_id=$1")
            .bind(job.id)
            .fetch_all(&app.db)
            .await?;
    if used.is_empty() {
        return Ok(());
    }
    let run = LiveRun(Arc::new((app.clone(), job.clone())));
    let pins = run.pins().await?;
    for id in used {
        let pin = pins
            .iter()
            .find(|p| p.opt_in == id)
            .ok_or_else(|| anyhow::anyhow!("MCP catalog delivery opt-in revoked"))?;
        ensure!(
            run.current(&pin.scope(job)).await?.is_some(),
            "MCP catalog delivery no longer authorized"
        );
    }
    Ok(())
}
