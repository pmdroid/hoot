//! Durable, content-bound MCP guide review. No runtime network access.
use crate::broker::mcp::skill_review::Proposal;
use crate::{ApiError, App, auth};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(crate) const PURPOSE: &str = "external_mcp_skill/v1";

pub(crate) struct Pin<'a> {
    pub bundle: &'a str,
    pub setup: &'a str,
    pub settings_revision: i64,
    pub credential_revision: i64,
}

#[derive(Clone, Serialize, sqlx::FromRow)]
pub(crate) struct Snapshot {
    pub id: Uuid,
    pub plugin_id: String,
    pub uri: String,
    pub name: String,
    pub description: String,
    pub sha256: String,
    pub bytes: i32,
    pub read_tool: String,
    pub tool_revision: String,
}

#[derive(Serialize)]
pub(crate) struct Tool {
    pub name: String,
    pub revision: String,
}

const COLUMNS: &str = "id,plugin_id,uri,name,description,sha256,bytes,read_tool,tool_revision";

fn stale() -> ApiError {
    ApiError::new(
        axum::http::StatusCode::CONFLICT,
        "This review changed or expired. Preview the skill again.",
    )
}

pub(crate) async fn draft(
    app: &App,
    actor: &auth::Session,
    proposal: &Proposal,
    pin: Pin<'_>,
) -> Result<Uuid, ApiError> {
    let id = Uuid::new_v4();
    let body = crate::visuals::seal(&app.config, id, PURPOSE, proposal.instructions.as_bytes())?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, actor).await?;
    sqlx::query(
        "DELETE FROM mcp_skill_snapshots WHERE team_id=$1 AND approved_at IS NULL
      AND (expires_at<=now() OR (plugin_id=$2 AND actor=$3))",
    )
    .bind(&app.config.team_id)
    .bind(&proposal.installation.plugin)
    .bind(&actor.actor)
    .execute(&mut *tx)
    .await?;
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_skill_snapshots
      WHERE team_id=$1 AND generation=$2 AND approved_at IS NULL",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&mut *tx)
    .await?;
    if total >= 16 {
        return Err(ApiError::bad(
            "Too many pending MCP skill reviews. Wait for an existing preview to expire.",
        ));
    }
    sqlx::query("INSERT INTO mcp_skill_snapshots
      (id,team_id,generation,plugin_id,install_revision,bundle_digest,setup_revision,
       settings_revision,credential_revision,uri,name,description,sha256,bytes,key_id,markdown,actor,session_id)
      VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)")
      .bind(id).bind(&app.config.team_id).bind(app.config.generation)
      .bind(&proposal.installation.plugin).bind(proposal.installation.revision)
      .bind(pin.bundle).bind(pin.setup).bind(pin.settings_revision).bind(pin.credential_revision)
      .bind(&proposal.uri).bind(&proposal.name).bind(&proposal.description).bind(&proposal.sha256)
      .bind(proposal.instructions.len() as i32).bind(&app.config.key_id)
      .bind(body).bind(&actor.actor).bind(&actor.id).execute(&mut *tx).await?;
    let current: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE id=$1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if !current {
        return Err(stale());
    }
    tx.commit().await?;
    Ok(id)
}

pub(crate) async fn approve(
    app: &App,
    actor: &auth::Session,
    plugin: &str,
    id: Uuid,
    sha256: &str,
    tool: &Tool,
) -> Result<(), ApiError> {
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, actor).await?;
    let uri: Option<String> = sqlx::query_scalar(
        "SELECT uri FROM mcp_skill_snapshots_current()
      WHERE id=$1 AND team_id=$2 AND generation=$3 AND plugin_id=$4 AND actor=$5 AND session_id=$6
      AND sha256=$7 AND approved_at IS NULL AND expires_at>now()",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(plugin)
    .bind(&actor.actor)
    .bind(&actor.id)
    .bind(sha256)
    .fetch_optional(&mut *tx)
    .await?;
    let uri = uri.ok_or_else(stale)?;
    let (total, matching): (i64, i64) = sqlx::query_as("SELECT count(*),
       count(*) FILTER (WHERE plugin_id=$3 AND uri=$4)
       FROM mcp_skill_snapshots_current() WHERE team_id=$1 AND generation=$2 AND approved_at IS NOT NULL")
       .bind(&app.config.team_id).bind(app.config.generation).bind(plugin).bind(&uri).fetch_one(&mut *tx).await?;
    if matching != 0 {
        return Err(ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "Revoke the approved snapshot before replacing it.",
        ));
    }
    if total >= 16 {
        return Err(ApiError::bad("Revoke a skill before approving another."));
    }
    // Retire prior disconnected/replaced installations with the same URI.
    sqlx::query("UPDATE mcp_skill_snapshots SET revoked_at=now(), markdown=NULL
      WHERE team_id=$1 AND generation=$2 AND plugin_id=$3 AND uri=$4 AND approved_at IS NOT NULL AND revoked_at IS NULL")
      .bind(&app.config.team_id).bind(app.config.generation).bind(plugin).bind(&uri).execute(&mut *tx).await?;
    sqlx::query("UPDATE mcp_skill_snapshots SET approved_at=now(),read_tool=$2,tool_revision=$3 WHERE id=$1")
        .bind(id).bind(&tool.name).bind(&tool.revision).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,'mcp_skill.approved')")
        .bind(&app.config.team_id)
        .bind(&actor.actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn revoke(
    app: &App,
    actor: &auth::Session,
    plugin: &str,
    id: Uuid,
) -> Result<(), ApiError> {
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, actor).await?;
    let changed = sqlx::query("UPDATE mcp_skill_snapshots SET revoked_at=now(), markdown=NULL
      WHERE id=$1 AND team_id=$2 AND generation=$3 AND plugin_id=$4 AND approved_at IS NOT NULL AND revoked_at IS NULL")
      .bind(id).bind(&app.config.team_id).bind(app.config.generation).bind(plugin).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(stale());
    }
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,'mcp_skill.revoked')")
        .bind(&app.config.team_id)
        .bind(&actor.actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn approved(app: &App, plugin: Option<&str>) -> Result<Vec<Snapshot>> {
    let query = format!(
        "SELECT {COLUMNS} FROM mcp_skill_snapshots_current()
      WHERE team_id=$1 AND generation=$2 AND ($3::text IS NULL OR plugin_id=$3)
      AND approved_at IS NOT NULL ORDER BY name,id LIMIT 16"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(plugin)
        .fetch_all(&app.db)
        .await?)
}

pub(crate) async fn current(app: &App, id: Uuid, sha256: &str) -> Result<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM mcp_skill_snapshots_current()
      WHERE id=$1 AND team_id=$2 AND generation=$3 AND sha256=$4 AND approved_at IS NOT NULL)",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(sha256)
    .fetch_one(&app.db)
    .await?;
    ensure!(ok, "MCP skill review is no longer valid");
    Ok(())
}

pub(crate) async fn read(app: &App, snapshot: &Snapshot) -> Result<String> {
    let (key_id, markdown): (String, Vec<u8>) = sqlx::query_as(
        "SELECT key_id,markdown FROM mcp_skill_snapshots_current()
       WHERE id=$1 AND team_id=$2 AND generation=$3 AND sha256=$4 AND approved_at IS NOT NULL",
    )
    .bind(snapshot.id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&snapshot.sha256)
    .fetch_one(&app.db)
    .await?;
    let body = crate::visuals::open(&app.config, &key_id, snapshot.id, PURPOSE, &markdown)?;
    ensure!(
        body.len() == snapshot.bytes as usize
            && format!("{:x}", Sha256::digest(&body)) == snapshot.sha256,
        "stored MCP skill failed integrity checking"
    );
    String::from_utf8(body).context("stored MCP skill is not UTF-8")
}
