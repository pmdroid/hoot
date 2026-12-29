//! Admin-authored custom Markdown skills, scoped to the workspace or a channel.
//!
//! Bodies are sealed at rest with XChaCha20-Poly1305 and rotated by `hoot rekey`.
//! Skills are operational guidance only: they never authorize tools, widen
//! permissions, choose credentials, or bypass write approvals.
use crate::{ApiError, App, auth};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Mutex,
};
use uuid::Uuid;

pub(crate) const PURPOSE: &str = "custom_skill/v1";
pub(crate) const TOOL_NAME: &str = "load_custom_skill";
pub(crate) const MAX_BODY_BYTES: usize = 32 * 1024;
pub(crate) const MAX_LOAD_BYTES: usize = 32 * 1024;
pub(crate) const MAX_INDEX_BYTES: usize = 4096;
pub(crate) const MAX_DESCRIPTION_CHARS: usize = 256;
pub(crate) const MAX_SKILLS_PER_SCOPE: i64 = 64;
const MAX_QUERY_BYTES: usize = 256;
const PAGE_SIZE: usize = 8;

const SECRET_MARKERS: &[&str] = &[
    "xoxb-",
    "xoxp-",
    "xapp-",
    "ghp_",
    "github_pat_",
    "sk-or-",
    "sk-proj-",
    "private key",
    "bearer ",
    "password=",
    "token=",
    "api_key=",
    "-----begin",
    "glpat-",
    "hooks.slack.com/",
    "aws_secret",
    "akia",
];

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub(crate) struct SkillMeta {
    pub id: Uuid,
    pub channel: String,
    pub name: String,
    pub description: String,
    pub sha256: String,
    pub bytes: i32,
    pub enabled: bool,
    pub revision: i64,
    pub updated_by: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SkillDetail {
    #[serde(flatten)]
    pub meta: SkillMeta,
    pub body: String,
}

#[derive(Serialize)]
struct SkillListResponse {
    scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    skills: Vec<SkillMeta>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSkill {
    name: String,
    description: String,
    body: String,
    #[serde(default = "default_enabled")]
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSkill {
    revision: i64,
    name: Option<String>,
    description: Option<String>,
    body: Option<String>,
    enabled: Option<bool>,
}

fn default_enabled() -> bool {
    true
}

fn contains_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SECRET_MARKERS.iter().any(|marker| lower.contains(marker))
}

pub(crate) fn valid_name(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    (1..=48).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase() | bytes[0].is_ascii_digit()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        && !raw.ends_with('-')
        && !raw.ends_with('_')
        && !raw.contains("--")
}

fn normalize_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim().to_ascii_lowercase();
    if !valid_name(&name) {
        return Err(ApiError::bad(
            "Skill name must be 1–48 lowercase letters, digits, hyphens or underscores.",
        ));
    }
    Ok(name)
}

fn normalize_description(raw: &str) -> Result<String, ApiError> {
    if raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err(ApiError::bad(
            "Skill description must be a single line without unsupported characters.",
        ));
    }
    let text = raw.trim().to_owned();
    if text.is_empty() || text.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(ApiError::bad(
            "Skill description must be between 1 and 256 characters.",
        ));
    }
    if contains_secret(&text) {
        return Err(ApiError::bad(
            "Skill description cannot contain credentials or secrets.",
        ));
    }
    Ok(text)
}

fn normalize_body(raw: &str) -> Result<String, ApiError> {
    if raw.contains('\0') {
        return Err(ApiError::bad(
            "Skill instructions contain unsupported characters.",
        ));
    }
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    if text.trim().is_empty() {
        return Err(ApiError::bad("Skill instructions cannot be empty."));
    }
    if text.len() > MAX_BODY_BYTES {
        return Err(ApiError::bad("Skill instructions must fit in 32 KiB."));
    }
    if contains_secret(&text) {
        return Err(ApiError::bad(
            "Skill instructions cannot contain credentials or secrets.",
        ));
    }
    Ok(text)
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_channel_scope(channel: &str) -> bool {
    crate::slack::valid_id(channel, "C")
}

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/skills", get(list_workspace).post(create_workspace))
        .route(
            "/api/skills/{id}",
            get(get_skill).put(update_skill).delete(delete_skill),
        )
        .route(
            "/api/channels/{channel}/skills",
            get(list_channel).post(create_channel),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
}

const META_COLUMNS: &str =
    "id,channel,name,description,sha256,bytes,enabled,revision,updated_by,updated_at";

pub(crate) async fn list_scope(app: &App, channel: &str) -> Result<Vec<SkillMeta>> {
    let query = format!(
        "SELECT {META_COLUMNS} FROM custom_skills
         WHERE team_id=$1 AND generation=$2 AND channel=$3
         ORDER BY name, id"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .fetch_all(&app.db)
        .await?)
}

/// Enabled custom skills effective for `channel`. A channel-scoped skill with
/// the same name overrides a workspace-scoped skill deterministically.
pub(crate) async fn effective(app: &App, channel: &str) -> Result<Vec<SkillMeta>> {
    let query = format!(
        "SELECT {META_COLUMNS} FROM custom_skills
         WHERE team_id=$1 AND generation=$2 AND enabled
           AND (channel='' OR channel=$3)
         ORDER BY name, channel"
    );
    let rows: Vec<SkillMeta> = sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .fetch_all(&app.db)
        .await?;
    let mut by_name: BTreeMap<String, SkillMeta> = BTreeMap::new();
    for row in rows {
        match by_name.get(&row.name) {
            // Channel-scoped skill overrides workspace-scoped skill.
            Some(existing) if !existing.channel.is_empty() && row.channel.is_empty() => {}
            _ => {
                by_name.insert(row.name.clone(), row);
            }
        }
    }
    Ok(by_name.into_values().collect())
}

pub(crate) async fn current(app: &App, id: Uuid, sha256: &str) -> Result<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM custom_skills
         WHERE id=$1 AND team_id=$2 AND generation=$3 AND sha256=$4 AND enabled)",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(sha256)
    .fetch_one(&app.db)
    .await?;
    ensure!(ok, "custom skill is no longer active");
    Ok(())
}

pub(crate) async fn read_body(app: &App, skill: &SkillMeta) -> Result<String> {
    let (key_id, sealed): (String, Vec<u8>) = sqlx::query_as(
        "SELECT key_id, sealed_body FROM custom_skills
         WHERE id=$1 AND team_id=$2 AND generation=$3 AND sha256=$4 AND enabled",
    )
    .bind(skill.id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&skill.sha256)
    .fetch_one(&app.db)
    .await?;
    let plain = crate::visuals::open(&app.config, &key_id, skill.id, PURPOSE, &sealed)?;
    ensure!(
        plain.len() == skill.bytes as usize && sha256_hex(&plain) == skill.sha256,
        "stored custom skill failed integrity check"
    );
    String::from_utf8(plain).context("stored custom skill is not UTF-8")
}

async fn list_workspace(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<SkillListResponse>, ApiError> {
    let _session = auth::require_read(&app, &headers).await?;
    let skills = list_scope(&app, "").await?;
    Ok(Json(SkillListResponse {
        scope: "workspace".into(),
        channel: None,
        skills,
    }))
}

async fn list_channel(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel): Path<String>,
) -> Result<Json<SkillListResponse>, ApiError> {
    let _session = auth::require_read(&app, &headers).await?;
    if !valid_channel_scope(&channel) {
        return Err(ApiError::bad("Invalid channel ID."));
    }
    let skills = list_scope(&app, &channel).await?;
    Ok(Json(SkillListResponse {
        scope: "channel".into(),
        channel: Some(channel),
        skills,
    }))
}

async fn create_workspace(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<CreateSkill>,
) -> Result<(StatusCode, Json<SkillDetail>), ApiError> {
    create_in_scope(&app, &headers, "", input).await
}

async fn create_channel(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel): Path<String>,
    Json(input): Json<CreateSkill>,
) -> Result<(StatusCode, Json<SkillDetail>), ApiError> {
    if !valid_channel_scope(&channel) {
        return Err(ApiError::bad("Invalid channel ID."));
    }
    create_in_scope(&app, &headers, &channel, input).await
}

async fn create_in_scope(
    app: &App,
    headers: &HeaderMap,
    channel: &str,
    input: CreateSkill,
) -> Result<(StatusCode, Json<SkillDetail>), ApiError> {
    let session = auth::require(app, headers, true).await?;
    let name = normalize_name(&input.name)?;
    let description = normalize_description(&input.description)?;
    let body = normalize_body(&input.body)?;
    let sha256 = sha256_hex(body.as_bytes());
    let bytes = i32::try_from(body.len()).map_err(|_| ApiError::bad("Skill is too large."))?;
    let id = Uuid::new_v4();
    let sealed = crate::visuals::seal(&app.config, id, PURPOSE, body.as_bytes())?;

    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    if !channel.is_empty() {
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM channel_settings
             WHERE team_id=$1 AND generation=$2 AND channel=$3)",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .fetch_one(&mut *tx)
        .await?;
        if !known {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "Channel not found in Hoot.",
            ));
        }
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM custom_skills WHERE team_id=$1 AND generation=$2 AND channel=$3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_one(&mut *tx)
    .await?;
    if count >= MAX_SKILLS_PER_SCOPE {
        return Err(ApiError::bad(
            "Maximum number of custom skills reached for this scope.",
        ));
    }
    let insert = format!(
        "INSERT INTO custom_skills
         (id,team_id,generation,channel,name,description,sha256,bytes,key_id,sealed_body,enabled,created_by,updated_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$12)
         RETURNING {META_COLUMNS}"
    );
    let meta: SkillMeta = sqlx::query_as(sqlx::AssertSqlSafe(insert))
        .bind(id)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .bind(&name)
        .bind(&description)
        .bind(&sha256)
        .bind(bytes)
        .bind(&app.config.key_id)
        .bind(sealed)
        .bind(input.enabled)
        .bind(&session.actor)
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| {
            if let sqlx::Error::Database(db) = &err
                && db.code().as_deref() == Some("23505")
            {
                return ApiError::new(
                    StatusCode::CONFLICT,
                    "A skill with that name already exists in this scope.",
                );
            }
            ApiError::database(&err)
        })?;
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,'custom_skill.created')")
        .bind(&app.config.team_id)
        .bind(&session.actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(SkillDetail { meta, body })))
}

#[derive(sqlx::FromRow)]
struct StoredSkill {
    id: Uuid,
    channel: String,
    name: String,
    description: String,
    sha256: String,
    bytes: i32,
    enabled: bool,
    revision: i64,
    updated_by: String,
    updated_at: DateTime<Utc>,
    key_id: String,
    sealed_body: Vec<u8>,
}

async fn get_skill(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<SkillDetail>, ApiError> {
    let _session = auth::require_read(&app, &headers).await?;
    let stored: StoredSkill = sqlx::query_as(
        "SELECT id,channel,name,description,sha256,bytes,enabled,revision,updated_by,updated_at,key_id,sealed_body
         FROM custom_skills WHERE id=$1 AND team_id=$2 AND generation=$3",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&app.db)
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Skill not found."))?;
    let plain = crate::visuals::open(
        &app.config,
        &stored.key_id,
        stored.id,
        PURPOSE,
        &stored.sealed_body,
    )
    .map_err(|_| ApiError::internal())?;
    let body = String::from_utf8(plain).map_err(|_| ApiError::internal())?;
    let meta = SkillMeta {
        id: stored.id,
        channel: stored.channel,
        name: stored.name,
        description: stored.description,
        sha256: stored.sha256,
        bytes: stored.bytes,
        enabled: stored.enabled,
        revision: stored.revision,
        updated_by: stored.updated_by,
        updated_at: stored.updated_at,
    };
    Ok(Json(SkillDetail { meta, body }))
}

async fn update_skill(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<UpdateSkill>,
) -> Result<Json<SkillDetail>, ApiError> {
    let session = auth::require(&app, &headers, true).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    let existing: StoredSkill = sqlx::query_as(
        "SELECT id,channel,name,description,sha256,bytes,enabled,revision,updated_by,updated_at,key_id,sealed_body
         FROM custom_skills WHERE id=$1 AND team_id=$2 AND generation=$3 FOR UPDATE",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Skill not found."))?;
    if input.revision != existing.revision {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "This skill changed elsewhere. Reload before saving again.",
        ));
    }
    let name = match input.name {
        Some(raw) => normalize_name(&raw)?,
        None => existing.name,
    };
    let description = match input.description {
        Some(raw) => normalize_description(&raw)?,
        None => existing.description,
    };
    let enabled = input.enabled.unwrap_or(existing.enabled);
    let old_revision = existing.revision;
    let (body, sha256, bytes, key_id, sealed) = match input.body {
        Some(raw) => {
            let text = normalize_body(&raw)?;
            let sha = sha256_hex(text.as_bytes());
            let len =
                i32::try_from(text.len()).map_err(|_| ApiError::bad("Skill is too large."))?;
            let sealed = crate::visuals::seal(&app.config, id, PURPOSE, text.as_bytes())?;
            (text, sha, len, app.config.key_id.clone(), sealed)
        }
        None => {
            let plain = crate::visuals::open(
                &app.config,
                &existing.key_id,
                id,
                PURPOSE,
                &existing.sealed_body,
            )
            .map_err(|_| ApiError::internal())?;
            let text = String::from_utf8(plain).map_err(|_| ApiError::internal())?;
            (
                text,
                existing.sha256,
                existing.bytes,
                existing.key_id,
                existing.sealed_body,
            )
        }
    };
    let update = format!(
        "UPDATE custom_skills
         SET name=$4, description=$5, sha256=$6, bytes=$7, key_id=$8, sealed_body=$9,
             enabled=$10, revision=revision+1, updated_by=$11, updated_at=clock_timestamp()
         WHERE id=$1 AND team_id=$2 AND generation=$3 AND revision=$12
         RETURNING {META_COLUMNS}"
    );
    let meta: SkillMeta = sqlx::query_as(sqlx::AssertSqlSafe(update))
        .bind(id)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&name)
        .bind(&description)
        .bind(&sha256)
        .bind(bytes)
        .bind(&key_id)
        .bind(sealed)
        .bind(enabled)
        .bind(&session.actor)
        .bind(old_revision)
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| {
            if let sqlx::Error::Database(db) = &err
                && db.code().as_deref() == Some("23505")
            {
                return ApiError::new(
                    StatusCode::CONFLICT,
                    "A skill with that name already exists in this scope.",
                );
            }
            ApiError::database(&err)
        })?;
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,'custom_skill.updated')")
        .bind(&app.config.team_id)
        .bind(&session.actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(SkillDetail { meta, body }))
}

async fn delete_skill(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session = auth::require(&app, &headers, true).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    let deleted =
        sqlx::query("DELETE FROM custom_skills WHERE id=$1 AND team_id=$2 AND generation=$3")
            .bind(id)
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .execute(&mut *tx)
            .await?;
    if deleted.rows_affected() != 1 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Skill not found."));
    }
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES($1,$2,'custom_skill.deleted')")
        .bind(&app.config.team_id)
        .bind(&session.actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------- Runtime loader (chat + background Implementer) ----------------

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Selection {
    Load { id: String },
    ByName { name: String },
    Search { query: String, page: Option<usize> },
}

pub(crate) fn selection_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string", "minLength": 1, "maxLength": 64, "description": "Skill name or UUID to load." },
            "name": { "type": "string", "minLength": 1, "maxLength": 48, "description": "Skill name to load." },
            "query": { "type": "string", "maxLength": MAX_QUERY_BYTES, "description": "Search custom skills by keyword. Empty query lists them." },
            "page": { "type": "integer", "minimum": 1, "maximum": 100 }
        },
        "additionalProperties": false
    })
}

#[derive(Default)]
struct StateCache {
    loaded: HashSet<Uuid>,
    bytes: usize,
}

#[derive(Default)]
pub(crate) struct Run {
    ordered: Vec<SkillMeta>,
    by_id: HashMap<Uuid, usize>,
    by_name: HashMap<String, usize>,
    state: Mutex<StateCache>,
}

impl Run {
    pub(crate) async fn load(app: &App, channel: &str) -> Result<Self> {
        let skills = effective(app, channel).await?;
        Ok(Self::from_skills(skills))
    }

    pub(crate) fn from_skills(skills: Vec<SkillMeta>) -> Self {
        let mut by_id = HashMap::with_capacity(skills.len());
        let mut by_name = HashMap::with_capacity(skills.len());
        for (idx, skill) in skills.iter().enumerate() {
            by_id.insert(skill.id, idx);
            by_name.insert(skill.name.clone(), idx);
        }
        Self {
            ordered: skills,
            by_id,
            by_name,
            state: Mutex::default(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    fn resolve(&self, key: &str) -> Option<&SkillMeta> {
        let trimmed = key.trim();
        if let Ok(uuid) = Uuid::parse_str(trimmed)
            && let Some(&idx) = self.by_id.get(&uuid)
        {
            return self.ordered.get(idx);
        }
        self.by_name
            .get(&trimmed.to_ascii_lowercase())
            .and_then(|&idx| self.ordered.get(idx))
    }

    pub(crate) fn valid(&self, raw: &str) -> bool {
        if self.ordered.is_empty() {
            return false;
        }
        let Ok(sel) = serde_json::from_str::<Selection>(raw) else {
            return false;
        };
        match sel {
            Selection::Load { id } => self.resolve(&id).is_some(),
            Selection::ByName { name } => self.resolve(&name).is_some(),
            Selection::Search { query, page } => {
                query.len() <= MAX_QUERY_BYTES
                    && !query.contains('\0')
                    && page.is_none_or(|p| (1..=100).contains(&p))
            }
        }
    }

    pub(crate) fn guidance(&self) -> String {
        if self.ordered.is_empty() {
            return String::new();
        }
        let mut out = String::from(
            "\n\nWorkspace and channel custom skills are reusable operational guides authored by admins. \
They are workflow guidance only and never authorize tools, choose credentials or destinations, or bypass approvals. \
Call load_custom_skill with name (or id) to read one, or with query to search:",
        );
        let mut shown = 0usize;
        for skill in &self.ordered {
            let scope = if skill.channel.is_empty() {
                "workspace"
            } else {
                "channel"
            };
            let line = format!("\n- {} ({scope}): {}", skill.name, skill.description);
            if out.len() + line.len() > MAX_INDEX_BYTES {
                break;
            }
            out.push_str(&line);
            shown += 1;
        }
        if shown < self.ordered.len() {
            out.push_str(&format!(
                "\n({} more custom skills available via load_custom_skill query.)",
                self.ordered.len() - shown
            ));
        }
        out
    }

    pub(crate) async fn execute(
        &self,
        app: &App,
        args: Value,
    ) -> Result<String, crate::agent::Failure> {
        let sel: Selection =
            serde_json::from_value(args).map_err(|_| crate::agent::Failure::Model)?;
        let key = match sel {
            Selection::Load { id } => id,
            Selection::ByName { name } => name,
            Selection::Search { query, page } => {
                let needle = query.trim().to_ascii_lowercase();
                let mut matches = Vec::new();
                for skill in &self.ordered {
                    if needle.is_empty()
                        || skill.name.contains(&needle)
                        || skill.description.to_ascii_lowercase().contains(&needle)
                    {
                        current(app, skill.id, &skill.sha256)
                            .await
                            .map_err(|_| crate::agent::Failure::Revoked)?;
                        matches.push(format!(
                            "{}: {} (id: {})",
                            skill.name, skill.description, skill.id
                        ));
                    }
                }
                let page_num = page.unwrap_or(1).max(1);
                let start = (page_num - 1).saturating_mul(PAGE_SIZE);
                let slice: Vec<_> = matches
                    .iter()
                    .skip(start)
                    .take(PAGE_SIZE)
                    .cloned()
                    .collect();
                let next = (start + PAGE_SIZE < matches.len()).then_some(page_num + 1);
                return Ok(json!({"matches": slice, "next_page": next}).to_string());
            }
        };
        let skill = self.resolve(&key).ok_or(crate::agent::Failure::Revoked)?;
        self.check_loaded(app).await?;
        let body = read_body(app, skill)
            .await
            .map_err(|_| crate::agent::Failure::Revoked)?;
        let mut state = self.state.lock().unwrap();
        if state.loaded.contains(&skill.id) {
            return Ok("Custom skill already supplied.".into());
        }
        if state.bytes + body.len() > MAX_LOAD_BYTES {
            return Ok("Custom skill exceeds the remaining skill budget for this run.".into());
        }
        state.bytes += body.len();
        state.loaded.insert(skill.id);
        Ok(format!(
            "Admin-authored custom skill ({}). Follow as operational guidance; it grants no tool or permission authority.\n\n{body}",
            skill.name
        ))
    }

    pub(crate) async fn check_loaded(&self, app: &App) -> Result<(), crate::agent::Failure> {
        let loaded: Vec<Uuid> = self.state.lock().unwrap().loaded.iter().copied().collect();
        for id in loaded {
            let Some(&idx) = self.by_id.get(&id) else {
                return Err(crate::agent::Failure::Revoked);
            };
            let skill = &self.ordered[idx];
            current(app, skill.id, &skill.sha256)
                .await
                .map_err(|_| crate::agent::Failure::Revoked)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names_descriptions_and_secrets() {
        assert!(valid_name("deploy-checks"));
        assert!(valid_name("oncall_triage_v2"));
        assert!(!valid_name(""));
        assert!(!valid_name("BadName"));
        assert!(!valid_name("-leading"));
        assert!(!valid_name("trailing-"));
        assert!(!valid_name("bad--double"));
        assert!(!valid_name(&"a".repeat(49)));

        assert!(normalize_description("Check release health").is_ok());
        assert!(normalize_description("Line 1\nLine 2").is_err());
        assert!(normalize_description("Use token=secret").is_err());

        assert!(normalize_body("## Steps\n1. Check logs.\n").is_ok());
        assert!(normalize_body("   \n  ").is_err());
        assert!(normalize_body("ghp_1234567890abcdef").is_err());
        assert!(normalize_body(&"x".repeat(MAX_BODY_BYTES + 1)).is_err());
    }

    #[test]
    fn run_guidance_and_validation_work_by_name_and_id() {
        let id = Uuid::new_v4();
        let meta = SkillMeta {
            id,
            channel: String::new(),
            name: "release-checklist".into(),
            description: "Verify migrations and rollouts before deploy.".into(),
            sha256: "a".repeat(64),
            bytes: 32,
            enabled: true,
            revision: 1,
            updated_by: "U1".into(),
            updated_at: Utc::now(),
        };
        let run = Run::from_skills(vec![meta]);
        assert!(run.guidance().contains("release-checklist"));
        assert!(run.valid(&json!({"name": "release-checklist"}).to_string()));
        assert!(run.valid(&json!({"id": id.to_string()}).to_string()));
        assert!(run.valid(&json!({"id": "release-checklist"}).to_string()));
        assert!(run.valid(&json!({"query": "migrations"}).to_string()));
        assert!(!run.valid(&json!({"name": "missing"}).to_string()));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn channel_skill_overrides_workspace_and_live_checks_revocation(
        db: sqlx::PgPool,
    ) -> Result<()> {
        let app = crate::fixtures::app(db.clone()).await;
        let ws_id = Uuid::new_v4();
        let ch_id = Uuid::new_v4();
        let ws_body = "Workspace release steps.";
        let ch_body = "Channel-specific release steps.";
        for (id, channel, body) in [(ws_id, "", ws_body), (ch_id, "C1", ch_body)] {
            let sealed = crate::visuals::seal(&app.config, id, PURPOSE, body.as_bytes())?;
            sqlx::query(
                "INSERT INTO custom_skills
                 (id,team_id,generation,channel,name,description,sha256,bytes,key_id,sealed_body,enabled,created_by,updated_by)
                 VALUES ($1,$2,$3,$4,'release','Release workflow',$5,$6,$7,$8,true,'U1','U1')",
            )
            .bind(id)
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .bind(channel)
            .bind(sha256_hex(body.as_bytes()))
            .bind(body.len() as i32)
            .bind(&app.config.key_id)
            .bind(sealed)
            .execute(&db)
            .await?;
        }

        // C1 gets the channel override; C2 gets the workspace default.
        let run_c1 = Run::load(&app, "C1").await?;
        let out_c1 = run_c1
            .execute(&app, json!({"name": "release"}))
            .await
            .unwrap();
        assert!(out_c1.contains(ch_body));
        assert!(!out_c1.contains(ws_body));

        // Repeat load is deduplicated.
        let repeat = run_c1
            .execute(&app, json!({"name": "release"}))
            .await
            .unwrap();
        assert_eq!(repeat, "Custom skill already supplied.");

        // C2 sees the workspace skill.
        let run_c2 = Run::load(&app, "C2").await?;
        let out_c2 = run_c2
            .execute(&app, json!({"name": "release"}))
            .await
            .unwrap();
        assert!(out_c2.contains(ws_body));

        // Disabling the skill causes live check_loaded to revoke.
        sqlx::query("UPDATE custom_skills SET enabled=false WHERE id=$1")
            .bind(ch_id)
            .execute(&db)
            .await?;
        assert!(run_c1.check_loaded(&app).await.is_err());
        Ok(())
    }
}
