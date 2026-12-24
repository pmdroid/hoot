use super::*;
use crate::repositories::{Assignment, valid_repository};
use serde::Serialize;

#[derive(Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub(crate) struct Setting {
    pub(crate) repositories: Option<Vec<String>>,
    revision: i64,
}

impl Setting {
    pub(crate) fn assignment(&self, name: &str) -> Option<Assignment> {
        if !valid_repository(name) {
            return None;
        }
        let name = name.to_ascii_lowercase();
        self.repositories
            .as_ref()
            .is_none_or(|repositories| repositories.contains(&name))
            .then_some(Assignment {
                name,
                revision: self.revision,
            })
    }
}

pub(super) async fn state(app: &App, channel: &str) -> sqlx::Result<Setting> {
    sqlx::query_as(
        "SELECT repository_allowlist AS repositories, repository_policy_revision AS revision
         FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_one(&app.db)
    .await
}

pub(crate) async fn offered(app: &App, job: &Job) -> Option<Setting> {
    if job.scheduled
        || job.watch_parent.is_some()
        || job.team_id != app.config.team_id
        || job.generation != app.config.generation
    {
        return None;
    }
    let setting = state(app, &job.channel).await.ok()?;
    (!setting.repositories.as_ref().is_some_and(Vec::is_empty)).then_some(setting)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    mode: Mode,
    #[serde(default)]
    repositories: Vec<String>,
    revision: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Any,
    Selected,
    Off,
}

fn selected(repositories: Vec<String>) -> Result<Vec<String>, ApiError> {
    if repositories.is_empty() || repositories.len() > 32 {
        return Err(ApiError::bad("Enter between 1 and 32 repositories."));
    }
    if repositories.iter().any(|repo| !valid_repository(repo)) {
        return Err(ApiError::bad("Enter each repository as owner/repo."));
    }
    let mut names: Vec<_> = repositories
        .iter()
        .map(|repo| repo.to_ascii_lowercase())
        .collect();
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

pub(super) async fn get(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel): Path<String>,
) -> Result<Json<Setting>, ApiError> {
    let session = auth::require_read(&app, &headers).await?;
    authorized_row(&app, &session.actor, &channel).await?;
    Ok(Json(state(&app, &channel).await?))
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
            "Only a Hoot admin can manage repository access.",
        ));
    }
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid repository access settings."))?;
    let repositories = match change.mode {
        Mode::Any if change.repositories.is_empty() => None,
        Mode::Off if change.repositories.is_empty() => Some(Vec::new()),
        Mode::Selected => Some(selected(change.repositories)?),
        _ => {
            return Err(ApiError::bad(
                "Choose Only selected to specify repositories.",
            ));
        }
    };
    authorized_row(&app, &actor, &channel).await?;
    let mut tx = app.db.begin().await?;
    let setting = sqlx::query_as(
        "UPDATE channel_settings
         SET repository_allowlist=$4, repository_policy_revision=repository_policy_revision+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND repository_policy_revision=$5
         RETURNING repository_allowlist AS repositories, repository_policy_revision AS revision",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .bind(repositories)
    .bind(change.revision)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(conflict)?;
    audit(&mut tx, &app.config.team_id, &actor, "channel.repositories").await?;
    tx.commit().await?;
    Ok(Json(setting))
}
