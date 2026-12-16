//! Virtual Markdown files. Consumers get authorized snapshots only. No path
//! ever reaches a filesystem. PAS-3951/3953/3954 supply the callers.
#![allow(dead_code)]

mod crypto;
pub(crate) mod dashboard;
pub(crate) mod links;
pub(crate) mod maintenance;
pub(crate) mod personal;
#[cfg(test)]
mod tests;

use crate::{Access, App, Config, Grant, Operation, Workspace, policy};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const MAX_FILES: usize = 64;
const MAX_HISTORY: usize = 5;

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

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Scope {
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

#[derive(Serialize, Deserialize)]
pub(crate) struct Version {
    pub revision: i64,
    pub title: String,
    pub markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<links::Link>,
    pub sources: Vec<Source>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct File {
    pub id: Uuid,
    pub path: String,
    pub learned_at: DateTime<Utc>,
    pub current: Version,
    pub history: Vec<Version>,
}

pub(crate) fn valid_path(path: &str) -> bool {
    fn slug(s: &str) -> bool {
        (1..=48).contains(&s.len())
            && s.as_bytes()[0].is_ascii_lowercase()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }
    path.strip_suffix(".md")
        .and_then(|p| p.split_once('/'))
        .is_some_and(|(topic, name)| slug(topic) && slug(name))
}

impl Audience<'_> {
    async fn verify(&self, app: &App) -> Result<()> {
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

    fn permits(&self, app: &App, w: &Workspace, sources: &[Source], now: DateTime<Utc>) -> bool {
        !sources.is_empty()
            && sources.iter().all(|s| {
                s.scope == *self.scope
                    && !s.run.is_nil()
                    && s.verified_at <= now
                    && now < s.expires_at
                    && s.team_id == app.config.team_id
                    && s.app_id == app.config.app_id
                    && s.generation == app.config.generation
                    && !s.grants.is_empty()
                    && s.grants.iter().all(|g| self.allowed(app, w, Some(g)))
            })
    }

    /// Filter before matching, ordering or rendering, including history.
    pub async fn search(&self, app: &App, query: &str) -> Result<Vec<File>> {
        if query.len() > 256 {
            return Err(Error::Invalid);
        }
        self.verify(app).await?;
        self.search_verified(app, query).await
    }

    pub(crate) async fn recalled(app: &App, job: &crate::Job) -> Result<Vec<File>> {
        crate::policy::verify_audience(app, job)
            .await
            .map_err(|_| Error::Denied)?;
        let scope = Scope::Channel {
            channel: job.channel.clone(),
            revision: job.scope_revision,
        };
        let audience = Audience {
            scope: &scope,
            actor: &job.actor,
            pinned: Some(job.grants.as_ref().ok_or(Error::Denied)?.0.as_slice()),
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            audience.search_verified(app, ""),
        )
        .await
        .map_err(|_| Error::Storage)?
    }

    async fn search_verified(&self, app: &App, query: &str) -> Result<Vec<File>> {
        let key = self.scope.key(&app.config)?;
        let mut tx = app.db.begin().await?;
        // Do not return an old snapshot after a concurrent purge commits.
        sqlx::query("SELECT 1 FROM note_scopes WHERE scope=$1 FOR SHARE")
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?;
        let mut files = load(app, &mut tx, &key).await?;
        let w = self.live(app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        let query = query.to_lowercase();
        files.retain_mut(|f| {
            if f.path.starts_with("personal/")
                && !f
                    .current
                    .sources
                    .iter()
                    .all(|s| s.actor.as_deref() == Some(self.actor))
            {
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
        Ok(files)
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

    pub async fn index(&self, app: &App) -> Result<String> {
        let mut markdown = String::from("# MEMORY.md\n");
        for f in self.search(app, "").await? {
            markdown.push_str(&format!("- [{}]({})\n", f.current.title, f.path));
        }
        Ok(markdown)
    }
}

async fn clock(db: &mut PgConnection) -> Result<DateTime<Utc>> {
    Ok(sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(db)
        .await?)
}

async fn load(app: &App, db: &mut PgConnection, key: &[u8]) -> Result<Vec<File>> {
    sqlx::query_as::<_, crypto::Row>(
        "SELECT id, revision, expires_at, sealed FROM note_files
         WHERE scope=$1 AND expires_at>clock_timestamp() LIMIT $2",
    )
    .bind(key)
    .bind(MAX_FILES as i64)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|row| row.open(&app.config, key))
    .collect()
}

pub(crate) async fn cleanup(db: &PgPool) -> Result<()> {
    for sql in [
        "DELETE FROM note_files WHERE expires_at<=now()",
        "DELETE FROM note_operations WHERE expires_at<=now()",
    ] {
        sqlx::query(sql).execute(db).await?;
    }
    Ok(())
}
