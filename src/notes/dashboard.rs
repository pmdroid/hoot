use super::{Error, File, Version, crypto, resolver};
use crate::{ApiError, App, auth, slack};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/memory", get(list))
        .route("/api/memory/{id}", get(document))
        .route("/api/memory/{id}/revisions/{revision}", get(revision))
        .route("/api/channels/{channel}/memory", get(scoped_list))
        .route("/api/channels/{channel}/memory/{id}", get(scoped_document))
        .route(
            "/api/channels/{channel}/memory/{id}/revisions/{revision}",
            get(scoped_revision),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filters {
    q: Option<String>,
    channel: Option<String>,
    topic: Option<String>,
    path: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Serialize)]
struct Page {
    items: Vec<Summary>,
    total: usize,
    last_updated: Option<DateTime<Utc>>,
    channels: BTreeMap<String, usize>,
    topics: BTreeMap<String, usize>,
}

#[derive(Serialize)]
struct Summary {
    id: Uuid,
    channel: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_by: Option<String>,
    title: String,
    updated_at: DateTime<Utc>,
    snippet: String,
}

fn author(path: &str, version: &Version) -> Option<String> {
    if !path.starts_with("channel/") {
        return None;
    }
    version.sources.first()?.actor.clone()
}

struct Visible {
    channel: String,
    scope_revision: i64,
    file: File,
}

async fn visible(
    app: &App,
    headers: &HeaderMap,
    history: bool,
) -> Result<Vec<Visible>, ApiError> {
    let actor = auth::member_actor(app, headers, false).await?;
    let scopes: Vec<(String, i64)> = sqlx::query_as(
        "SELECT channel,scope_revision FROM channel_settings
         WHERE team_id=$1 AND generation=$2 AND active AND channel LIKE 'C%'
         ORDER BY channel",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_all(&app.db)
    .await?;
    let mut result = Vec::new();
    for (channel, revision) in scopes {
        let Ok(capability) = resolver::Capability::channel(app, &actor, &channel, revision, true)
        else {
            continue;
        };
        let audience = capability.audience(None);
        let files = if history {
            audience.search(app, "").await
        } else {
            audience.search_current(app, "").await
        };
        match files {
            Ok(files) => result.extend(files.into_iter().map(|file| Visible {
                channel: channel.clone(),
                scope_revision: revision,
                file,
            })),
            Err(Error::Denied) => continue,
            Err(_) => return Err(ApiError::internal()),
        }
    }
    Ok(result)
}

// Free-form Markdown has no attested destination or label. Remove both
// before matching, including reference definitions and multiline labels.
fn display(markdown: &str) -> String {
    use pulldown_cmark::{Event, Parser, Tag};
    let parser = Parser::new(markdown);
    let mut ranges: Vec<_> = parser
        .reference_definitions()
        .iter()
        .map(|(_, def)| def.span.clone())
        .collect();
    ranges.extend(parser.into_offset_iter().filter_map(|(event, range)| {
        matches!(
            event,
            Event::Start(Tag::Link { .. } | Tag::Image { .. } | Tag::HtmlBlock)
        )
        .then_some(range)
    }));
    ranges.sort_by_key(|r| r.start);
    let mut safe = String::new();
    let mut end = 0;
    for range in ranges {
        if range.start >= end {
            safe.push_str(&markdown[end..range.start]);
            safe.push_str("[redacted]");
        }
        end = end.max(range.end);
    }
    safe.push_str(&markdown[end..]);
    safe.split('\n')
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if line.contains(['<', '>', '@'])
                || line.contains("://")
                || line.contains("]:")
                || lower.contains("www.")
                || lower.contains(".md")
                || line
                    .split_whitespace()
                    .any(|w| w.contains('#') && !w.trim_matches('#').is_empty())
            {
                "[redacted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn snippet(value: &str, query: &str) -> Option<String> {
    let lower = value.to_lowercase();
    let pos = lower.find(query)?;
    let mut remaining = pos;
    let before = value
        .chars()
        .take_while(|ch| {
            if remaining == 0 {
                return false;
            }
            remaining = remaining.saturating_sub(ch.to_lowercase().map(char::len_utf8).sum());
            true
        })
        .count();
    let start = before.saturating_sub(48);
    Some(
        value
            .chars()
            .skip(start)
            .take(160.max(query.chars().count() + 48))
            .collect(),
    )
}

async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    filters: Result<Query<Filters>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page>, ApiError> {
    let Query(filters) = filters.map_err(|_| ApiError::bad("Invalid memory filters."))?;
    list_impl(app, headers, filters).await
}

async fn scoped_list(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel): Path<String>,
    filters: Result<Query<Filters>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page>, ApiError> {
    if !matches!(channel.as_str(), c if crate::slack::valid_id(c, "C")) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Memory unavailable."));
    }
    let Query(mut filters) = filters.map_err(|_| ApiError::bad("Invalid memory filters."))?;
    if filters.channel.as_deref().is_some_and(|c| c != channel) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Memory unavailable."));
    }
    filters.channel = Some(channel);
    list_impl(app, headers, filters).await
}

async fn list_impl(app: App, headers: HeaderMap, filters: Filters) -> Result<Json<Page>, ApiError> {
    let invalid = || ApiError::bad("Invalid memory filters.");
    let limit = filters.limit.unwrap_or(25);
    let query = filters.q.unwrap_or_default();
    if !(1..=100).contains(&limit) || query.len() > 256 {
        return Err(invalid());
    }
    let query = query.trim().to_lowercase();
    let path_filter = filters.path.as_deref().unwrap_or_default();
    let mut items = Vec::new();
    let mut channels = BTreeMap::new();
    let mut topics = BTreeMap::new();
    for Visible { channel, file, .. } in visible(&app, &headers, false).await? {
        let Some((topic, _)) = file.path.split_once('/') else {
            continue;
        };
        let current = file.current;
        let Some(snippet) = snippet(&display(&current.markdown), &query)
            .or_else(|| snippet(&current.title, &query))
            .or_else(|| snippet(&file.path, &query))
        else {
            continue;
        };
        if filters.channel.as_ref().is_some_and(|c| c != &channel)
            || filters
                .topic
                .as_deref()
                .is_some_and(|t| t != topic && !file.path.starts_with(&format!("{t}/")))
            || (!path_filter.is_empty()
                && if path_filter.ends_with(".md") {
                    file.path != path_filter
                } else {
                    file.path != path_filter && !file.path.starts_with(&format!("{path_filter}/"))
                })
        {
            continue;
        }
        *channels.entry(channel.clone()).or_default() += 1;
        *topics.entry(topic.to_owned()).or_default() += 1;
        items.push(Summary {
            id: file.id,
            channel,
            saved_by: author(&file.path, &current),
            path: file.path,
            title: current.title,
            updated_at: current.updated_at,
            snippet,
        });
    }
    items.sort_by_key(|item| (std::cmp::Reverse(item.updated_at), item.id));
    Ok(Json(Page {
        total: items.len(),
        last_updated: items.first().map(|i| i.updated_at),
        channels,
        topics,
        items: items
            .into_iter()
            .skip(filters.offset.unwrap_or_default())
            .take(limit)
            .collect(),
    }))
}

#[derive(Serialize)]
struct Revision {
    id: String,
    revision: i64,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct Document {
    id: Uuid,
    channel: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_by: Option<String>,
    title: String,
    revision: i64,
    markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<super::links::Link>,
    learned_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    last_verified_at: Option<DateTime<Utc>>,
    source_message_ts: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    origins: Vec<super::FactOrigin>,
    revisions: Vec<Revision>,
}

async fn scoped_document(
    State(app): State<App>,
    headers: HeaderMap,
    Path((channel, id)): Path<(String, String)>,
) -> Result<Json<Document>, ApiError> {
    read(&app, &headers, id, None, Some(channel)).await
}

async fn scoped_revision(
    State(app): State<App>,
    headers: HeaderMap,
    Path((channel, id, revision)): Path<(String, String, String)>,
) -> Result<Json<Document>, ApiError> {
    read(&app, &headers, id, Some(revision), Some(channel)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeQuery {
    channel: Option<String>,
}

async fn document(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Document>, ApiError> {
    read(&app, &headers, id, None, query.channel).await
}

async fn revision(
    State(app): State<App>,
    headers: HeaderMap,
    Path((id, revision)): Path<(String, String)>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Document>, ApiError> {
    read(&app, &headers, id, Some(revision), query.channel).await
}

async fn read(
    app: &App,
    headers: &HeaderMap,
    id: String,
    requested: Option<String>,
    required_channel: Option<String>,
) -> Result<Json<Document>, ApiError> {
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "Memory unavailable.");
    let Visible {
        channel,
        scope_revision,
        file,
    } = visible(app, headers, true)
        .await?
        .into_iter()
        .find(|v| {
            v.file.id.to_string() == id
                && required_channel
                    .as_deref()
                    .is_none_or(|channel| channel == v.channel)
        })
        .ok_or_else(missing)?;
    let mut revisions = Vec::new();
    let mut selected = requested.is_none().then_some(&file.current);
    for version in &file.history {
        let tag = crypto::tag(&app.config, ("dashboard", file.id, version.revision))
            .map_err(|_| ApiError::internal())?;
        let id = Uuid::from_slice(&tag[..16])
            .map_err(|_| ApiError::internal())?
            .to_string();
        if requested.as_ref() == Some(&id) {
            selected = Some(version);
        }
        revisions.push(Revision {
            id,
            revision: version.revision,
            updated_at: version.updated_at,
        });
    }
    let version = selected.ok_or_else(missing)?;
    let source_message_ts = messages(app, &channel, scope_revision, version).await?;
    Ok(Json(Document {
        id: file.id,
        channel,
        saved_by: author(&file.path, version),
        path: file.path,
        title: version.title.clone(),
        revision: version.revision,
        markdown: display(&version.markdown),
        link: version.link.clone(),
        learned_at: file.learned_at,
        updated_at: version.updated_at,
        last_verified_at: version.sources.iter().map(|s| s.verified_at).max(),
        origins: version.origins.clone(),
        source_message_ts,
        revisions,
    }))
}

async fn messages(
    app: &App,
    channel: &str,
    revision: i64,
    version: &Version,
) -> Result<Vec<String>, ApiError> {
    let runs: Vec<_> = version.sources.iter().map(|s| s.run).collect();
    let mut timestamps: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT ts FROM queue_runs WHERE team_id=$1 AND generation=$2
         AND channel=$3 AND scope_revision=$4 AND id=ANY($5) AND admitted
         AND expires_at>clock_timestamp() ORDER BY ts",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .bind(revision)
    .bind(runs)
    .fetch_all(&app.db)
    .await?;
    timestamps.retain(|ts| slack::timestamp(ts));
    Ok(timestamps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_only_sees_redacted_text() {
        for markdown in [
            "![hidden](https://hidden.example)",
            "[hidden\nlabel][x]\n\n[x]: /hidden",
            "<#C3|hidden>",
            "See (#hidden)",
            "https://hidden.example",
            "<a href='hidden'>hidden</a>",
            "[hidden](private/hidden.md)",
        ] {
            assert!(snippet(&display(markdown), "hidden").is_none());
        }
        let text = format!("{}matching text", "İ".repeat(200));
        assert!(snippet(&text, "matching").unwrap().contains("matching"));
    }
}
