use super::*;
use crate::queue::history::daily;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    query: String,
    before: Option<Uuid>,
}

#[derive(Serialize)]
pub(super) struct Page {
    channel: String,
    days: i32,
    entries: Vec<daily::Excerpt>,
    more: bool,
}

pub(super) async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<Filter>,
) -> Result<Json<Page>, ApiError> {
    let actor = auth::member_actor(&app, &headers, true).await?;
    let (_, _, revision, _) = channel(&app, &actor, &id).await?;
    if input.query.len() > 512 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Search is too long.",
        ));
    }
    let q = input.query.trim().to_lowercase();
    let mut entries = Vec::new();
    daily::visit(&app, &id, revision, input.before, |entry, _| {
        if q.is_empty() || entry.text.to_lowercase().contains(&q) {
            entries.push(entry);
        }
        entries.len() <= 20
    })
    .await
    .map_err(|_| ApiError::internal())?;
    let more = entries.len() > 20;
    entries.truncate(20);
    let mut tx = app.db.begin().await?;
    lock_workspace(&app, &mut tx).await.map_err(problem)?;
    lock_channel(&app, &mut tx, &id, revision)
        .await
        .map_err(problem)?;
    let days:i32=sqlx::query_scalar("SELECT memory_days FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3")
        .bind(&app.config.team_id).bind(app.config.generation).bind(&id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(Page {
        channel: id,
        days,
        entries,
        more,
    }))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Edit {
    Delete { id: Uuid },
    Retention { previous: i32, days: i32 },
}

pub(super) async fn edit(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    Json(input): Json<Edit>,
) -> Result<StatusCode, ApiError> {
    let session = auth::require(&app, &headers, true).await?;
    let (_, _, revision, _) = channel(&app, &session.actor, &channel_id).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    lock_workspace(&app, &mut tx).await.map_err(problem)?;
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let current:i32=sqlx::query_scalar("SELECT memory_days FROM channel_settings
        WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active AND scope_revision=$4 FOR UPDATE")
        .bind(team).bind(generation).bind(&channel_id).bind(revision).fetch_optional(&mut *tx).await?.ok_or_else(unavailable)?;
    let action = match input {
        Edit::Delete { id } => {
            let deleted=sqlx::query("DELETE FROM memory_history WHERE team_id=$1 AND generation=$2 AND channel=$3 AND scope_revision=$4 AND id=$5")
                .bind(team).bind(generation).bind(&channel_id).bind(revision).bind(id).execute(&mut *tx).await?;
            if deleted.rows_affected() != 1 {
                return Err(unavailable());
            }
            "memory_history.deleted"
        }
        Edit::Retention { previous, days } => {
            if !(1..=3650).contains(&days) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "Choose 1 to 3650 days.",
                ));
            }
            if previous != current {
                return Err(problem(Error::Conflict));
            }
            sqlx::query("DELETE FROM memory_history WHERE team_id=$1 AND generation=$2 AND channel=$3 AND scope_revision=$4 AND created_at<=now()-make_interval(days=>$5)")
                .bind(team).bind(generation).bind(&channel_id).bind(revision).bind(days.min(current)).execute(&mut *tx).await?;
            sqlx::query("UPDATE channel_settings SET memory_days=$4 WHERE team_id=$1 AND generation=$2 AND channel=$3")
                .bind(team).bind(generation).bind(&channel_id).bind(days).execute(&mut *tx).await?;
            "memory_history.retention"
        }
    };
    crate::audit(&mut tx, team, &session.actor, action).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
