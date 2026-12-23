use super::*;
use crate::github_cache::{Assignment, valid_repository};
use serde::Serialize;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Setting {
    repository: Option<String>,
    revision: i64,
}

pub(super) async fn state(app: &App, channel: &str) -> sqlx::Result<Setting> {
    sqlx::query_as(
        "SELECT github_repository AS repository, github_repository_revision AS revision
         FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_one(&app.db)
    .await
}

pub(crate) async fn offered(app: &App, job: &Job) -> Option<Assignment> {
    if job.scheduled
        || job.watch_parent.is_some()
        || job.team_id != app.config.team_id
        || job.generation != app.config.generation
    {
        return None;
    }
    let setting = state(app, &job.channel).await.ok()?;
    let name = setting.repository.filter(|name| valid_repository(name))?;
    Some(Assignment {
        name,
        revision: setting.revision,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    repository: Option<String>,
    revision: i64,
}

pub(super) async fn save(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel): Path<String>,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Setting>, ApiError> {
    let (actor, admin) = member(&app, &headers, true).await?;
    if !admin {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only a Hoot admin can assign a GitHub repository.",
        ));
    }
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid GitHub repository assignment."))?;
    if change
        .repository
        .as_deref()
        .is_some_and(|repo| !valid_repository(repo))
    {
        return Err(ApiError::bad("Enter a GitHub repository as owner/repo."));
    }
    authorized_row(&app, &actor, &channel).await?;
    let mut tx = app.db.begin().await?;
    let setting = sqlx::query_as(
        "UPDATE channel_settings
         SET github_repository=$4, github_repository_revision=github_repository_revision+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND github_repository_revision=$5
         RETURNING github_repository AS repository, github_repository_revision AS revision",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .bind(
        change
            .repository
            .as_ref()
            .map(|repo| repo.to_ascii_lowercase()),
    )
    .bind(change.revision)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(conflict)?;
    audit(&mut tx, &app.config.team_id, &actor, "channel.github_cache").await?;
    tx.commit().await?;
    Ok(Json(setting))
}
