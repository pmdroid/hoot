mod history;
use super::{
    Author, Change, Document, Error, HISTORY, Scope, Source, lock_channel, lock_workspace,
};
use crate::{ApiError, App, auth};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post, put},
};
use serde::{Deserialize, Serialize};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/memory/channels", get(channels))
        .route(
            "/api/channels/{channel}/memory-history",
            post(history::list).put(history::edit),
        )
        .route(
            "/api/channels/{channel}/automatic-memory",
            put(update_recall),
        )
        .route(
            "/api/channels/{channel}/memory-document",
            get(read).put(write),
        )
        .route("/api/channels/{channel}/memory-changes", get(changes))
}

#[derive(Serialize)]
struct Channel {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
    #[serde(flatten)]
    details: Option<Details>,
}

#[derive(Serialize)]
struct Details {
    revision: i64,
    updated_at: Option<chrono::DateTime<chrono::Utc>>,
    source: Option<String>,
}

#[derive(Deserialize)]
struct Directory {
    #[serde(default)]
    previews: bool,
}

#[derive(Serialize)]
struct Choices {
    channels: Vec<Channel>,
}

#[derive(Serialize)]
struct View {
    channel: String,
    channel_name: String,
    can_edit: bool,
    automatic: bool,
    #[serde(flatten)]
    document: Document,
}

/// One saved change. It carries no document text.
#[derive(Serialize, sqlx::FromRow)]
struct Entry {
    revision: i64,
    at: chrono::DateTime<chrono::Utc>,
    /// The Slack user who saved it in the dashboard or approved Hoot's draft.
    actor: String,
    /// `dashboard` or `slack`.
    source: String,
    /// `replace`, `append` or `edit`.
    kind: String,
    bytes_before: i32,
    bytes_after: i32,
}

#[derive(Serialize)]
struct History {
    channel: String,
    changes: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Put {
    markdown: String,
    revision: i64,
}

fn unavailable() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "Memory unavailable.")
}

fn problem(error: Error) -> ApiError {
    match error {
        Error::Denied => unavailable(),
        Error::Invalid => ApiError::new(StatusCode::BAD_REQUEST, "Invalid Markdown or revision."),
        Error::Conflict => ApiError::new(
            StatusCode::CONFLICT,
            "Memory changed. Reload and try again.",
        ),
        Error::Storage => ApiError::internal(),
    }
}

async fn allowed(app: &App, actor: &str, channel: &str) -> bool {
    crate::slack::valid_id(channel, "C")
        && app
            .slack
            .channel(channel, Some(actor))
            .await
            .is_ok_and(|c| c.id == channel)
}

async fn channels(
    State(app): State<App>,
    headers: HeaderMap,
    Query(directory): Query<Directory>,
) -> Result<Json<Choices>, ApiError> {
    let actor = auth::member_actor(&app, &headers, false).await?;
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT c.channel,c.name,c.scope_revision FROM channel_settings c JOIN workspace w USING(team_id,generation)
         WHERE c.team_id=$1 AND c.generation=$2 AND w.active AND c.active ORDER BY c.name,c.channel",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_all(&app.db)
    .await?;
    let mut channels = Vec::new();
    for (id, name, revision) in rows {
        if allowed(&app, &actor, &id).await {
            // Only the directory needs excerpts. Recheck the scope under the
            // same locks as a full document read after Slack authorizes the actor.
            let (preview, details) = if directory.previews {
                let scope = Scope::channel(&app, &id).map_err(problem)?;
                let document = read_document(&app, &scope, &id, revision).await?;
                // Use the matching revision only. Some older documents have
                // no change record, so never guess the source or date.
                let change: Option<(chrono::DateTime<chrono::Utc>, String)> = sqlx::query_as(
                    "SELECT created_at,source FROM memory_changes
                     WHERE team_id=$1 AND generation=$2 AND scope_key=$3 AND revision=$4",
                )
                .bind(&app.config.team_id)
                .bind(app.config.generation)
                .bind(&scope.key)
                .bind(document.revision)
                .fetch_optional(&app.db)
                .await?;
                let (updated_at, source) = change.unzip();
                (
                    Some(document.markdown.chars().take(240).collect()),
                    Some(Details {
                        revision: document.revision,
                        updated_at,
                        source,
                    }),
                )
            } else {
                (None, None)
            };
            channels.push(Channel {
                id,
                name,
                preview,
                details,
            });
        }
    }
    Ok(Json(Choices { channels }))
}

async fn channel(app: &App, actor: &str, id: &str) -> Result<(Scope, String, i64, bool), ApiError> {
    if !allowed(app, actor, id).await {
        return Err(unavailable());
    }
    let row: Option<(String, i64, bool)> = sqlx::query_as(
        "SELECT name,scope_revision,conversation_recall FROM channel_settings
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .fetch_optional(&app.db)
    .await?;
    let (name, revision, automatic) = row.ok_or_else(unavailable)?;
    Ok((
        Scope::channel(app, id).map_err(problem)?,
        name,
        revision,
        automatic,
    ))
}

fn view(channel: String, channel_name: String, document: Document, automatic: bool) -> Json<View> {
    Json(View {
        channel,
        channel_name,
        document,
        can_edit: true,
        automatic,
    })
}

async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<View>, ApiError> {
    let actor = auth::member_actor(&app, &headers, false).await?;
    let (scope, name, channel_revision, automatic) = channel(&app, &actor, &id).await?;
    let document = read_document(&app, &scope, &id, channel_revision).await?;
    Ok(view(id, name, document, automatic))
}

async fn read_document(
    app: &App,
    scope: &Scope,
    id: &str,
    channel_revision: i64,
) -> Result<Document, ApiError> {
    let mut tx = app.db.begin().await?;
    lock_workspace(app, &mut tx).await.map_err(problem)?;
    lock_channel(app, &mut tx, id, channel_revision)
        .await
        .map_err(problem)?;
    let document = scope.read(app, &mut tx).await.map_err(problem)?;
    tx.commit().await?;
    Ok(document)
}

async fn write(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<Put>,
) -> Result<Json<View>, ApiError> {
    let session = auth::member_session(&app, &headers, true).await?;
    let actor = session.actor.clone();
    let (scope, name, channel_revision, automatic) = channel(&app, &actor, &id).await?;
    let mut tx = app.db.begin().await?;
    if input.markdown.trim().is_empty() {
        sqlx::query(
            "SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 AND active FOR UPDATE",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(unavailable)?;
        let archived:bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM memory_history WHERE team_id=$1 AND generation=$2 AND channel=$3)",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&id)
        .fetch_one(&mut *tx)
        .await?;
        if archived {
            auth::check_write(&mut tx, &session).await?;
        }
    } else {
        lock_workspace(&app, &mut tx).await.map_err(problem)?;
    }
    lock_channel(&app, &mut tx, &id, channel_revision)
        .await
        .map_err(problem)?;
    let author = Author {
        actor: &actor,
        source: Source::Dashboard,
        kind: "replace",
    };
    let change = Change::Replace(&input.markdown);
    let document = scope
        .change_by(&app, &mut tx, input.revision, change, Some(author))
        .await
        .map_err(problem)?;
    // Clearing the document is the dashboard's way to forget it.
    if document.markdown.trim().is_empty() {
        crate::queue::history::forget_channel(&app, &mut tx, &id)
            .await
            .map_err(|_| problem(Error::Storage))?;
    }
    tx.commit().await?;
    Ok(view(id, name, document, automatic))
}

/// Recent changes to this channel's document, newest first, for anyone who
/// can read the document.
async fn changes(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<History>, ApiError> {
    let actor = auth::member_actor(&app, &headers, false).await?;
    let (scope, _, channel_revision, _) = channel(&app, &actor, &id).await?;
    let mut tx = app.db.begin().await?;
    lock_workspace(&app, &mut tx).await.map_err(problem)?;
    lock_channel(&app, &mut tx, &id, channel_revision)
        .await
        .map_err(problem)?;
    let changes = sqlx::query_as(
        "SELECT revision,created_at AS at,actor,source,kind,bytes_before,bytes_after
         FROM memory_changes WHERE team_id=$1 AND generation=$2 AND scope_key=$3
         ORDER BY revision DESC LIMIT $4",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&scope.key)
    .bind(HISTORY)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(History {
        channel: id,
        changes,
    }))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    enabled: bool,
}

async fn update_recall(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    Json(input): Json<Recall>,
) -> Result<Json<Recall>, ApiError> {
    let session = auth::require(&app, &headers, true).await?;
    let (_, _, revision, _) = channel(&app, &session.actor, &channel_id).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    lock_workspace(&app, &mut tx).await.map_err(problem)?;
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let enabled:bool=sqlx::query_scalar("SELECT conversation_recall FROM channel_settings
       WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active AND scope_revision=$4 FOR UPDATE")
       .bind(team).bind(generation).bind(&channel_id).bind(revision)
       .fetch_optional(&mut *tx).await?.ok_or_else(unavailable)?;
    if enabled == input.enabled {
        return Err(problem(Error::Conflict));
    }
    sqlx::query("UPDATE channel_settings SET conversation_recall=$4 WHERE team_id=$1 AND generation=$2 AND channel=$3")
        .bind(team).bind(generation).bind(&channel_id).bind(input.enabled).execute(&mut *tx).await?;
    if !input.enabled {
        sqlx::query("UPDATE queue_threads SET recall_floor=seq,recall_run=NULL,recall_due=NULL WHERE team_id=$1 AND generation=$2 AND channel=$3")
            .bind(team).bind(generation).bind(&channel_id).execute(&mut *tx).await?;
    }
    let action = if input.enabled {
        "automatic_memory.enabled"
    } else {
        "automatic_memory.disabled"
    };
    crate::audit(&mut tx, team, &session.actor, action).await?;
    tx.commit().await?;
    Ok(Json(input))
}
