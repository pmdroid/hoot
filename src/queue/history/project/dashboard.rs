use super::*;
use crate::{ApiError, auth};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::get};

pub(crate) fn routes() -> Router<App> {
    Router::new().route("/api/projects", get(list).post(change))
}

async fn channels(
    app: &App,
    headers: &HeaderMap,
    write: bool,
) -> Result<(String, Vec<String>), ApiError> {
    let actor = auth::member_actor(app, headers, write).await?;
    let ids:Vec<String>=sqlx::query_scalar("SELECT DISTINCT channel FROM queue_threads JOIN channel_settings
        USING(team_id,generation,channel,scope_revision) WHERE team_id=$1 AND generation=$2 AND active AND project_state IS NOT NULL")
        .bind(&app.config.team_id).bind(app.config.generation).fetch_all(&app.db).await?;
    let mut visible = Vec::new();
    for id in ids {
        if app
            .slack
            .channel(&id, Some(&actor))
            .await
            .is_ok_and(|c| c.id == id)
        {
            visible.push(id)
        }
    }
    Ok((actor, visible))
}

async fn records(
    app: &App,
    db: &mut PgConnection,
    ids: Vec<String>,
    version: Option<Uuid>,
) -> Result<Vec<Record>> {
    Ok(sqlx::query_as(authorized!("SELECT t.*,a.access_scope FROM queue_threads t JOIN thread_access a
        USING(team_id,generation,channel,scope_revision)
        WHERE t.team_id=$1 AND t.generation=$2 AND t.channel=ANY($3) AND t.project_state IS NOT NULL
        AND t.project_scope=a.access_scope AND (t.project_until IS NULL OR t.project_until>clock_timestamp())
        AND ($4::uuid IS NULL OR t.project_version=$4) ORDER BY t.project_started DESC FOR UPDATE OF t"))
        .bind(&app.config.team_id).bind(app.config.generation).bind(ids).bind(version).fetch_all(db).await?)
}

async fn list(State(app): State<App>, headers: HeaderMap) -> Result<Json<Vec<Value>>, ApiError> {
    let (_, ids) = channels(&app, &headers, false).await?;
    let mut db = app.db.acquire().await?;
    Ok(Json(
        records(&app, &mut db, ids, None)
            .await?
            .iter()
            .map(|r| r.view(&app))
            .collect::<Result<_>>()?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    version: Uuid,
    change: Change,
}

async fn change(
    State(app): State<App>,
    headers: HeaderMap,
    Json(c): Json<Confirmation>,
) -> Result<Json<Value>, ApiError> {
    let (actor, ids) = channels(&app, &headers, true).await?;
    if !matches!(c.change, Change::End | Change::Forget) {
        return Err(ApiError::forbidden());
    }
    let mut tx = app.db.begin().await?;
    let r = records(&app, &mut tx, ids, Some(c.version))
        .await?
        .pop()
        .ok_or_else(ApiError::forbidden)?;
    let p = Project {
        change: c.change,
        text: None,
        number: None,
    };
    save(&app, &mut tx, &r, &p, &actor, None).await?;
    tx.commit().await?;
    tracing::info!(event="project.dashboard",change=?c.change,revision=%c.version);
    Ok(Json(json!({"ok":true})))
}
