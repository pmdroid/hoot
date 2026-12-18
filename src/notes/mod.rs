//! Virtual Markdown files. Consumers get authorized snapshots only. No path
//! ever reaches a filesystem. PAS-3951/3953/3954 supply the callers.
#![allow(dead_code)]

pub(crate) mod crypto;
pub(crate) mod dashboard;
#[cfg(test)]
pub(crate) mod index;
pub(crate) mod links;
pub(crate) mod maintenance;
pub(crate) mod personal;
pub(crate) mod resolver;
pub(crate) mod store;
#[cfg(test)]
mod tests;

use crate::{Access, App, Config, Grant, Operation, Workspace, policy};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quotas {
    pub document_bytes: usize, pub title_bytes: usize, pub files: usize, pub sources: usize, pub revisions: usize,
    pub retention_days: i64,
}
#[rustfmt::skip]
impl Default for Quotas {
    fn default() -> Self {
        Self { document_bytes: 16 * 1024, title_bytes: 256, files: 64, sources: 64, revisions: 128, retention_days: 0 }
    }
}
#[rustfmt::skip]
impl Quotas {
    pub(crate) fn from_env() -> anyhow::Result<Self> {
        fn setting(name: &str, default: usize, min: usize, max: usize) -> anyhow::Result<usize> {
            let Some(raw) = std::env::var_os(name) else { return Ok(default); };
            let n = raw.to_string_lossy().parse::<usize>().map_err(|_| anyhow::anyhow!("Invalid {name}"))?;
            anyhow::ensure!((min..=max).contains(&n), "{name} outside supported range");
            Ok(n)
        }
        Ok(Self {
            document_bytes: setting("HOOT_NOTE_MAX_BYTES", 16 * 1024, 64, 256 * 1024)?,
            title_bytes: setting("HOOT_NOTE_MAX_TITLE_BYTES", 256, 16, 1024)?,
            files: setting("HOOT_NOTE_MAX_FILES", 64, 1, 4096)?,
            sources: setting("HOOT_NOTE_MAX_SOURCES", 64, 1, 1024)?,
            revisions: setting("HOOT_NOTE_MAX_REVISIONS", 128, 1, 10000)?,
            retention_days: setting("HOOT_NOTE_RETENTION_DAYS", 0, 0, 3650)? as i64,
        })
    }
}

/// New durable memory has no deadline by default. Finite retention applies
/// only to new writes so pre-upgrade expiry records stay untouched.
pub(crate) fn durable_expiry(config: &Config, now: DateTime<Utc>) -> DateTime<Utc> {
    if config.notes.retention_days > 0 {
        now + chrono::Duration::days(config.notes.retention_days)
    } else {
        DateTime::from_timestamp(253402300799, 0).expect("valid durable deadline")
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Error {
    Denied,
    Invalid,
    Conflict,
    Storage,
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Scope {
    Workspace,
    Channel { channel: String, revision: i64 },
    Personal { sender: String, account: String },
}

impl Scope {
    pub(crate) fn key(&self, config: &Config) -> Result<Vec<u8>> {
        crypto::tag(config, ("scope", self))
    }
}

/// From verified host context. Runs supply their admission snapshot.
/// Dashboard callers use live grants. No author or admin override.
pub(crate) struct Audience<'a> {
    pub scope: &'a Scope,
    pub actor: &'a str,
    pub pinned: Option<&'a [Grant]>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Source {
    pub scope: Scope,
    pub run: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    pub grants: Vec<Grant>,
    pub team_id: String,
    pub app_id: String,
    pub generation: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_micros: Option<i64>,
    pub verified_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FactOrigin {
    pub line: usize,
    pub actor: String,
    pub author: String,
    pub saved_at: DateTime<Utc>,
    pub channel: String,
    pub thread_ts: String,
    pub message_ts: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Version {
    // Part of the encrypted revision. Never infer an author for legacy lines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<FactOrigin>,
    pub revision: i64,
    pub title: String,
    pub markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<links::Link>,
    pub sources: Vec<Source>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct File {
    pub id: Uuid,
    pub path: String,
    pub learned_at: DateTime<Utc>,
    pub current: Version,
    pub history: Vec<Version>,
}

#[rustfmt::skip]
pub(crate) fn valid_path(path: &str) -> bool {
    fn slug(s: &str) -> bool {
        (1..=48).contains(&s.len()) && s.as_bytes()[0].is_ascii_lowercase()
            && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }
    fn sensitive(s: &str) -> bool {
        ["xoxb-","xoxp-","xapp-","ghp_",concat!("git","hub_pat_"),"sk-proj-","sk-or-","authorization:","ghs_","gho_",
         "api_key=","api-key:","bearer ","private key","password=","token=","secret","password","token",
         "api-key","apikey","credential"].iter().any(|p| s.contains(p))
    }
    if path.len() > 240 || !path.ends_with(".md") || path.contains('\\') { return false; }
    let lower = path.to_ascii_lowercase();
    if lower == "memory.md" || lower == "skill.md" { return false; }
    let mut parts = path.split('/').peekable();
    let mut count = 0;
    while let Some(segment) = parts.next() {
        count += 1;
        if count > 16 || segment.is_empty() { return false; }
        let stem = if parts.peek().is_some() { segment } else {
            match segment.strip_suffix(".md") { Some(s) => s, None => return false }
        };
        if !slug(stem) || sensitive(stem) || stem == "skill" { return false; }
    }
    true
}

impl Audience<'_> {
    async fn verify(&self, app: &App) -> Result<()> {
        if matches!(self.scope, Scope::Workspace) {
            if !crate::slack::valid_id(self.actor, "UW") || self.actor == app.config.bot_user_id {
                return Err(Error::Denied);
            }
            let member = app
                .slack
                .member(self.actor)
                .await
                .map_err(|_| Error::Denied)?;
            if !member.eligible || member.id != self.actor || member.team_id != app.config.team_id {
                return Err(Error::Denied);
            }
            return Ok(());
        }
        let Scope::Channel { channel, .. } = self.scope else {
            return Err(Error::Denied);
        };
        if !channel.starts_with('C')
            || self.actor.is_empty()
            || self.actor == app.config.bot_user_id
        {
            return Err(Error::Denied);
        }
        let (member, info) = tokio::try_join!(
            app.slack.member(self.actor),
            app.slack.channel(channel, Some(self.actor))
        )
        .map_err(|_| Error::Denied)?;
        if !member.eligible
            || member.id != self.actor
            || member.team_id != app.config.team_id
            || info.id != *channel
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    async fn live(&self, app: &App, db: &mut PgConnection) -> Result<Workspace> {
        if matches!(self.scope, Scope::Workspace) {
            sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR SHARE")
                .bind(&app.config.team_id)
                .bind(app.config.generation)
                .fetch_optional(&mut *db)
                .await?;
            return sqlx::query_as(
                "SELECT * FROM workspace WHERE team_id=$1 AND generation=$2 AND workspace_memory",
            )
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .fetch_optional(db)
            .await?
            .ok_or(Error::Denied);
        }
        let Scope::Channel { channel, revision } = self.scope else {
            return Err(Error::Denied);
        };
        // Serialize policy changes with the final authorization decision.
        sqlx::query("SELECT 1 FROM workspace w JOIN channel_settings c USING(team_id,generation)
            JOIN channel_grants g ON (g.team_id,g.generation,g.channel)=(c.team_id,c.generation,c.channel)
            WHERE w.team_id=$1 AND w.generation=$2 AND c.channel=$3 FOR SHARE OF w,c,g")
            .bind(&app.config.team_id).bind(app.config.generation).bind(channel)
            .fetch_all(&mut *db).await?;
        let w: Workspace = sqlx::query_as(
            "SELECT * FROM channel_workspace WHERE team_id=$1 AND generation=$2
             AND channel=$3 AND scope_revision=$4 AND active",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .bind(revision)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Denied)?;
        if !self.allowed(app, &w, None) {
            return Err(Error::Denied);
        }
        Ok(w)
    }

    pub(crate) async fn workspace_publisher(&self, app: &App, db: &mut PgConnection) -> Result<()> {
        if matches!(self.scope, Scope::Workspace) && !resolver::admin(app, self.actor, db).await? {
            return Err(Error::Denied);
        }
        Ok(())
    }

    fn allowed(&self, app: &App, w: &Workspace, grant: Option<&Grant>) -> bool {
        let live: Vec<_> = w.approved().cloned().collect();
        let pinned = self.pinned.unwrap_or(&live);
        if grant.is_some_and(|g| {
            g.operation != Access::Read || !pinned.contains(g) || !live.contains(g)
        }) {
            return false;
        }
        let request = policy::Request {
            root: "notes",
            pinned: Some(pinned),
            operation: if grant.is_some() {
                Operation::PluginRead
            } else {
                Operation::History
            },
            plugin: grant.map_or("", |g| &g.plugin),
            ..policy::Request::activation(w, self.actor, &w.channel)
        };
        let decision = app.policy.decide(w, &request);
        decision.allowed && decision.revision == w.scope_revision
    }

    /// Durable provenance validity is separate from raw turn admission expiry.
    /// Re-check live grants and restrictions, never the source turn deadline.
    fn permits(&self, app: &App, w: &Workspace, sources: &[Source], now: DateTime<Utc>) -> bool {
        !sources.is_empty()
            && sources.iter().all(|s| {
                s.scope == *self.scope
                    && !s.run.is_nil()
                    && s.verified_at <= now
                    && s.team_id == app.config.team_id
                    && s.app_id == app.config.app_id
                    && s.generation == app.config.generation
                    && (matches!(self.scope, Scope::Workspace)
                        || (!s.grants.is_empty()
                            && s.grants.iter().all(|g| self.allowed(app, w, Some(g)))))
            })
    }

    fn source_live(&self, source: &Source, now: DateTime<Utc>) -> bool {
        now < source.expires_at
    }

    /// Filter before matching, ordering or rendering, including history.
    pub async fn search(&self, app: &App, query: &str) -> Result<Vec<File>> {
        if query.len() > 256 {
            return Err(Error::Invalid);
        }
        self.verify(app).await?;
        self.search_verified(app, query).await
    }

    pub(crate) async fn search_current(&self, app: &App, query: &str) -> Result<Vec<File>> {
        if query.len() > 256 {
            return Err(Error::Invalid);
        }
        self.verify(app).await?;
        Ok(self.authorized_with_history(app, query, false, None).await?.2)
    }

    pub(crate) async fn read_current(&self, app: &App, path: &str) -> Result<Option<File>> {
        if !valid_path(path) {
            return Err(Error::Invalid);
        }
        self.verify(app).await?;
        Ok(self
            .authorized_with_history(app, path, false, Some(path))
            .await?
            .2
            .into_iter()
            .find(|f| f.path == path))
    }

    pub(crate) async fn read_id(&self, app: &App, id: Uuid, history: bool) -> Result<Option<File>> {
        self.verify(app).await?;
        Ok(self.authorized_selection(app, "", history, None, Some(id)).await?.2.into_iter().next())
    }

    pub(crate) async fn recalled(app: &App, job: &crate::Job) -> Result<Vec<File>> {
        crate::policy::verify_audience(app, job)
            .await
            .map_err(|_| Error::Denied)?;
        let capability = resolver::Capability::job(app, job)?;
        capability.authorize(resolver::Action::Read)?;
        let audience =
            capability.audience(Some(job.grants.as_ref().ok_or(Error::Denied)?.0.as_slice()));
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            audience.authorized_with_history(app, "", false, None),
        )
        .await
        .map_err(|_| Error::Storage)?
        .map(|(_, _, files)| files)
    }

    async fn search_verified(&self, app: &App, query: &str) -> Result<Vec<File>> {
        Ok(self.authorized(app, query).await?.2)
    }

    pub(super) async fn authorized(
        &self,
        app: &App,
        query: &str,
    ) -> Result<(i64, Option<Vec<u8>>, Vec<File>)> {
        self.authorized_with_history(app, query, true, None).await
    }

    async fn authorized_with_history(
        &self,
        app: &App,
        query: &str,
        history: bool,
        path: Option<&str>,
    ) -> Result<(i64, Option<Vec<u8>>, Vec<File>)> {
        self.authorized_selection(app, query, history, path, None).await
    }

    async fn authorized_selection(
        &self,
        app: &App,
        query: &str,
        history: bool,
        path: Option<&str>,
        id: Option<Uuid>,
    ) -> Result<(i64, Option<Vec<u8>>, Vec<File>)> {
        let key = self.scope.key(&app.config)?;
        let mut tx = app.db.begin().await?;
        // Do not return an old snapshot after a concurrent purge commits.
        let marker: Option<(i64, Option<Vec<u8>>)> = sqlx::query_as(
            "SELECT index_generation,index_sealed FROM note_scopes WHERE scope=$1 FOR SHARE",
        )
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await?;
        let (generation, sealed) = marker.unwrap_or((0, None));
        let path_key = path.map(|path| crypto::path_key(&app.config, &key, path)).transpose()?;
        let mut files = load_with_history(app, &mut tx, &key, history, path_key.as_deref(), id).await?;
        let w = self.live(app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        let query = query.to_lowercase();
        files.retain_mut(|f| {
            if f.path.starts_with("personal/") {
                return false;
            }
            let visible =
                |v: &Version| v.expires_at > now && self.permits(app, &w, &v.sources, now);
            if !visible(&f.current) {
                return false;
            }
            f.history.retain(visible);
            [&f.path, &f.current.title, &f.current.markdown]
                .iter()
                .any(|s| s.to_lowercase().contains(&query))
        });
        files.sort_by(|a, b| a.path.cmp(&b.path));
        tx.commit().await?;
        if files
            .iter()
            .any(|f| f.current.link.is_some() || f.history.iter().any(|v| v.link.is_some()))
        {
            let live = crate::registry::load(app, None)
                .await
                .map_err(|_| Error::Storage)?;
            let active = |v: &Version| {
                v.link
                    .as_ref()
                    .is_none_or(|l| l.active(&live.tools.registry, Some(&w.grants)))
            };
            files.retain_mut(|f| {
                f.history.retain(active);
                active(&f.current)
            });
        }
        Ok((generation, sealed, files))
    }

    pub async fn read(&self, app: &App, path: &str) -> Result<Option<File>> {
        if !valid_path(path) {
            return Err(Error::Invalid);
        }
        Ok(self
            .search(app, path)
            .await?
            .into_iter()
            .find(|f| f.path == path))
    }

    #[cfg(test)]
    pub async fn index(&self, app: &App) -> Result<String> {
        self.index_within(app, index::MAX_BYTES).await
    }
}

async fn clock(db: &mut PgConnection) -> Result<DateTime<Utc>> {
    Ok(sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(db)
        .await?)
}

#[rustfmt::skip]
pub(crate) async fn load(app: &App, db: &mut PgConnection, key: &[u8]) -> Result<Vec<File>> {
    load_with_history(app, db, key, true, None, None).await
}

#[rustfmt::skip]
async fn load_with_history(app: &App, db: &mut PgConnection, key: &[u8], history: bool, path_key: Option<&[u8]>, id: Option<Uuid>) -> Result<Vec<File>> {
    let now = clock(&mut *db).await?;
    let rows: Vec<crypto::Row> = sqlx::query_as(
        "SELECT f.id, f.revision, f.expires_at, f.sealed, f.durable FROM note_files f
         WHERE f.scope=$1 AND f.expires_at>clock_timestamp()
           AND ($3::bytea IS NULL OR f.path_key IS NULL OR f.path_key=$3)
           AND ($4::uuid IS NULL OR f.id=$4)
           AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id)
         LIMIT $2",
    ).bind(key).bind(app.config.notes.files as i64).bind(path_key).bind(id).fetch_all(&mut *db).await?;
    let mut files = Vec::new();
    for row in rows {
        let legacy = !row.durable;
        let file = row.open(&app.config, key)?;
        if legacy && file.current.sources.iter().any(|s| now >= s.expires_at) {
            continue;
        }
        let mut file = file;
        if !history { file.history.clear(); }
        files.push(file);
    }
    let ids: Vec<_> = files.iter().map(|file| file.id).collect();
    let rows = sqlx::query_as::<_, crypto::RevisionRow>(
        "SELECT r.file_id, r.revision, r.path_key, r.expires_at, r.sealed FROM note_revisions r
         JOIN note_files f ON r.scope=f.scope AND r.file_id=f.id
         WHERE r.scope=$1 AND r.file_id=ANY($2) AND r.expires_at>clock_timestamp()
           AND ($3 OR r.revision=f.revision) ORDER BY r.file_id, r.revision DESC",
    ).bind(key).bind(&ids).bind(history).fetch_all(&mut *db).await?;
    let mut grouped: std::collections::HashMap<Uuid, Vec<Version>> = std::collections::HashMap::new();
    for row in rows {
        let id = row.file_id;
        grouped.entry(id).or_default().push(row.open(&app.config, key)?);
    }
    for file in &mut files {
        if let Some(mut versions) = grouped.remove(&file.id) {
            versions.sort_by_key(|v| std::cmp::Reverse(v.revision));
            if versions.first().is_some_and(|v| v.revision == file.current.revision) {
                file.current = versions.remove(0);
                file.history = versions;
            }
        }
    }
    Ok(files)
}

pub(crate) async fn cleanup(db: &PgPool) -> Result<()> {
    // Forgotten rows are hidden by their tombstones first. These deletes are
    // idempotent so a failed pass can resume after a restart. Content-free
    // forgotten tombstones stay to fence retained source turns.
    for sql in [
        "DELETE FROM note_revisions WHERE expires_at<=now()",
        "DELETE FROM note_files WHERE expires_at<=now()",
        "DELETE FROM note_revisions r USING note_deletions d WHERE r.scope=d.scope AND r.file_id=d.file_id AND d.forgotten_at IS NOT NULL",
        "DELETE FROM note_files f USING note_deletions d WHERE f.scope=d.scope AND f.id=d.file_id AND d.forgotten_at IS NOT NULL",
        "DELETE FROM note_deletions d WHERE d.forgotten_at IS NULL AND NOT EXISTS (SELECT FROM note_files f WHERE f.scope=d.scope AND f.id=d.file_id)",
        "DELETE FROM note_operations WHERE expires_at<=now()",
    ] {
        sqlx::query(sql).execute(db).await?;
    }
    Ok(())
}

/// Run scheduled maintenance under a short PostgreSQL lease. A crashed
/// replica releases it by expiry; a failed pass releases it for retry.
pub(crate) async fn maintain(app: &App) -> anyhow::Result<()> {
    let token = Uuid::new_v4();
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO note_maintenance(team_id,lease_owner,lease_until)
         VALUES ($1,$2,clock_timestamp()+interval '30 seconds')
         ON CONFLICT(team_id) DO UPDATE
         SET lease_owner=excluded.lease_owner,lease_until=excluded.lease_until
         WHERE note_maintenance.lease_until<=clock_timestamp()
         RETURNING lease_owner",
    )
    .bind(&app.config.team_id)
    .bind(token)
    .fetch_optional(&app.db)
    .await?;
    if claimed.is_none() {
        return Ok(());
    }
    let result = cleanup(&app.db).await;
    if result.is_ok()
        && let Err(error) = crate::recall::semantic::maintain(app).await
    {
        tracing::warn!(
            event = "memory.semantic",
            outcome = "failed",
            reason = "cleanup",
            ?error
        );
    }
    let released = sqlx::query(
        "UPDATE note_maintenance SET lease_until='-infinity'
         WHERE team_id=$1 AND lease_owner=$2",
    )
    .bind(&app.config.team_id)
    .bind(token)
    .execute(&app.db)
    .await;
    if let Err(error) = released {
        tracing::warn!(event = "notes.lease", outcome = "release_failed", ?error);
    }
    result.map_err(|_| anyhow::anyhow!("note cleanup failed"))
}
