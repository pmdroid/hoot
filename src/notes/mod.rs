//! A host-scoped Markdown document, not a collection of entries.
pub(crate) mod agent;
pub(crate) mod dashboard;
pub(crate) mod links;
mod personal;

pub(crate) use personal::direct_message;

use crate::{App, Job};
use hmac::Mac;
use serde::Serialize;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

pub(crate) const MAX_BYTES: usize = 16 * 1024;
const MAX_REVISION: i64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Serialize)]
enum ScopeKind<'a> {
    Channel(&'a str),
    Dm { sender: &'a str, address: &'a str },
}

pub(crate) struct Scope {
    key: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Document {
    pub(crate) markdown: String,
    pub(crate) revision: i64,
}

pub(crate) enum Change<'a> {
    Replace(&'a str),
    Append(&'a str),
    Edit { old: &'a str, new: &'a str },
}

impl Change<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Self::Replace(_) => "replace",
            Self::Append(_) => "append",
            Self::Edit { .. } => "edit",
        }
    }
}

/// How many changes the dashboard keeps for each document.
const HISTORY: i64 = 50;

/// The path a recorded change to a channel document took.
#[derive(Clone, Copy)]
pub(crate) enum Source {
    /// A member saved the document in the dashboard.
    Dashboard,
    /// Hoot saved the change for the person who asked in Slack.
    Slack,
}

/// Who a change to a channel document is recorded for.
pub(crate) struct Author<'a> {
    /// The Slack user who saved it or asked Hoot to.
    pub(crate) actor: &'a str,
    pub(crate) source: Source,
    /// The change as the person saw it: replace, append or edit.
    pub(crate) kind: &'a str,
}

fn tagged(app: &App, value: impl Serialize) -> Result<Vec<u8>> {
    tagged_with(&app.config, value)
}

// Scope keys and receipt keys are lookup identifiers. They use the index key,
// which stays the installation's first key, so they survive a key rotation.
fn tagged_with(config: &crate::Config, value: impl Serialize) -> Result<Vec<u8>> {
    let mut mac = config.index_key().mac();
    mac.update(b"hoot/plain-memory/v1");
    mac.update(
        &serde_json::to_vec(&(&config.app_id, &config.team_id, config.generation, value))
            .map_err(|_| Error::Storage)?,
    );
    Ok(mac.finalize().into_bytes().to_vec())
}

// `label` separates stored documents from pending drafts.
fn aad(
    config: &crate::Config,
    label: &str,
    key_id: &str,
    scope_key: &[u8],
    revision: i64,
) -> Result<Vec<u8>> {
    tagged_with(config, (label, key_id, scope_key, revision))
}

/// The value records no key ID, so the current key is tried first, then older
/// keys in order.
fn open_labelled<'a>(
    config: &'a crate::Config,
    label: &str,
    scope_key: &[u8],
    revision: i64,
    sealed: &[u8],
) -> Result<(&'a str, zeroize::Zeroizing<Vec<u8>>)> {
    for key in config.opening_keys() {
        let aad = aad(config, label, key.id(), scope_key, revision)?;
        if let Some(bytes) = key.open_joined(&aad, sealed) {
            return Ok((key.id(), bytes));
        }
    }
    Err(Error::Storage)
}

fn seal_labelled(
    config: &crate::Config,
    label: &str,
    scope_key: &[u8],
    revision: i64,
    msg: &[u8],
) -> Result<Vec<u8>> {
    let key = config.sealing_key();
    let aad = aad(config, label, key.id(), scope_key, revision)?;
    key.seal_joined(&aad, msg).map_err(|_| Error::Storage)
}

/// Open a stored document body and say which key opened it.
pub(crate) fn open_document<'a>(
    config: &'a crate::Config,
    scope_key: &[u8],
    revision: i64,
    sealed: &[u8],
) -> Result<(&'a str, zeroize::Zeroizing<Vec<u8>>)> {
    open_labelled(config, "document", scope_key, revision, sealed)
}

pub(crate) fn seal_document(
    config: &crate::Config,
    scope_key: &[u8],
    revision: i64,
    markdown: &[u8],
) -> Result<Vec<u8>> {
    seal_labelled(config, "document", scope_key, revision, markdown)
}

impl Scope {
    fn new(app: &App, kind: ScopeKind<'_>) -> Result<Self> {
        Ok(Self {
            key: tagged(app, ("scope", kind))?,
        })
    }

    pub(crate) fn channel(app: &App, channel: &str) -> Result<Self> {
        if !crate::slack::valid_id(channel, "C") {
            return Err(Error::Denied);
        }
        Self::new(app, ScopeKind::Channel(channel))
    }

    pub(crate) fn pin(&self, revision: i64) -> (Uuid, i64) {
        let mut id = [0; 16];
        id.copy_from_slice(&self.key[..16]);
        (Uuid::from_bytes(id), revision)
    }

    fn seal(&self, app: &App, revision: i64, markdown: &str) -> Result<Vec<u8>> {
        self.seal_as(app, "document", revision, markdown.as_bytes())
    }

    /// `label` keeps a stored document and a pending draft from standing in
    /// for each other.
    fn seal_as(&self, app: &App, label: &str, revision: i64, msg: &[u8]) -> Result<Vec<u8>> {
        seal_labelled(&app.config, label, &self.key, revision, msg)
    }

    fn open(&self, app: &App, revision: i64, sealed: &[u8]) -> Result<String> {
        let bytes = self.open_as(app, "document", revision, sealed)?;
        String::from_utf8(bytes).map_err(|_| Error::Storage)
    }

    fn open_as(&self, app: &App, label: &str, revision: i64, sealed: &[u8]) -> Result<Vec<u8>> {
        let (_, bytes) = open_labelled(&app.config, label, &self.key, revision, sealed)?;
        Ok(bytes.to_vec())
    }

    pub(crate) async fn read(&self, app: &App, db: &mut PgConnection) -> Result<Document> {
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT revision,sealed_markdown FROM memory_documents
             WHERE team_id=$1 AND generation=$2 AND scope_key=$3",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&self.key)
        .fetch_optional(db)
        .await?;
        match row {
            None => Ok(Document::default()),
            Some((revision, sealed)) => Ok(Document {
                markdown: self.open(app, revision, &sealed)?,
                revision,
            }),
        }
    }

    pub(crate) async fn change(
        &self,
        app: &App,
        tx: &mut Transaction<'_, Postgres>,
        expected: i64,
        change: Change<'_>,
    ) -> Result<Document> {
        self.change_by(app, tx, expected, change, None).await
    }

    /// Save a change and record who made it in the same transaction.
    pub(crate) async fn change_by(
        &self,
        app: &App,
        tx: &mut Transaction<'_, Postgres>,
        expected: i64,
        change: Change<'_>,
        author: Option<Author<'_>>,
    ) -> Result<Document> {
        let revision = expected
            .checked_add(1)
            .filter(|n| (1..=MAX_REVISION).contains(n))
            .ok_or(Error::Invalid)?;
        let current = self.read(app, tx).await?;
        if current.revision != expected {
            return Err(Error::Conflict);
        }
        let markdown = changed(&current.markdown, change)?;
        let sealed = self.seal(app, revision, &markdown)?;
        let wrote = if expected == 0 {
            sqlx::query("INSERT INTO memory_documents(team_id,generation,scope_key,revision,sealed_markdown)
                VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
                .bind(&app.config.team_id).bind(app.config.generation).bind(&self.key)
                .bind(revision).bind(sealed).execute(&mut **tx).await?
        } else {
            sqlx::query(
                "UPDATE memory_documents SET revision=$4,sealed_markdown=$5
                WHERE team_id=$1 AND generation=$2 AND scope_key=$3 AND revision=$6",
            )
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .bind(&self.key)
            .bind(revision)
            .bind(sealed)
            .bind(expected)
            .execute(&mut **tx)
            .await?
        };
        if wrote.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        if let Some(author) = author {
            let source = match author.source {
                Source::Dashboard => "dashboard",
                Source::Slack => "slack",
            };
            sqlx::query(
                "INSERT INTO memory_changes(team_id,generation,scope_key,revision,actor,source,kind,
                    bytes_before,bytes_after) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            )
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .bind(&self.key)
            .bind(revision)
            .bind(author.actor)
            .bind(source)
            .bind(author.kind)
            .bind(current.markdown.len() as i32)
            .bind(markdown.len() as i32)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "DELETE FROM memory_changes
                 WHERE team_id=$1 AND generation=$2 AND scope_key=$3 AND revision<=$4",
            )
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .bind(&self.key)
            .bind(revision - HISTORY)
            .execute(&mut **tx)
            .await?;
        }
        Ok(Document { markdown, revision })
    }
}

fn changed(current: &str, change: Change<'_>) -> Result<String> {
    let markdown = match change {
        Change::Replace(text) => text.to_owned(),
        Change::Append(text) if !text.trim().is_empty() => {
            let separator = if current.is_empty() || current.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            format!("{current}{separator}{text}")
        }
        Change::Append(_) => return Err(Error::Invalid),
        Change::Edit { old, new } => {
            let start = current.find(old).ok_or(Error::Conflict)?;
            // Count overlapping matches too: editing one must be unambiguous.
            if old.is_empty()
                || current[start + old.chars().next().unwrap().len_utf8()..].contains(old)
            {
                return Err(Error::Conflict);
            }
            current.replacen(old, new, 1)
        }
    };
    validate(&markdown)?;
    Ok(markdown)
}

pub(crate) fn validate(text: &str) -> Result<()> {
    if text.len() > MAX_BYTES
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(Error::Invalid);
    }
    let lower = text.to_lowercase();
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    let secrets = [
        "xoxb-",
        "xoxp-",
        "xapp-",
        "ghp_",
        "github_pat_",
        "sk-ant-",
        "sk-proj-",
        "authorization:",
        "apikey=",
        "api_key=",
        "password=",
        "password:",
        "passwd=",
        "access_key=",
        "secret=",
        "secret:",
        "token:",
        "client_secret=",
        "token=",
        "privatekey-----",
    ];
    let credential_url = text.split("://").skip(1).any(|rest| {
        rest.split(['/', '?', '#', ' ', '\r', '\n', '\t', ')', ']', '>', '"'])
            .next()
            .is_some_and(|authority| authority.contains('@'))
    });
    if lower.contains("bearer ") || credential_url || secrets.iter().any(|s| compact.contains(s)) {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// A message that plainly asks to change memory needs no engagement check.
pub(crate) fn requested(text: &str) -> bool {
    let input = text.trim().to_ascii_lowercase();
    let text = ["please ", "could you ", "can you "]
        .iter()
        .find_map(|prefix| input.strip_prefix(prefix))
        .unwrap_or(&input);
    // "Forget the project" and "forget this thread" erase project history,
    // which the project tool handles. They are not memory edits.
    if let Some(rest) = text.strip_prefix("forget ")
        && !rest.contains("memory")
        && rest.split_whitespace().take(3).any(|word| {
            matches!(
                word.trim_matches(|c: char| !c.is_alphanumeric()),
                "project" | "thread" | "history"
            )
        })
    {
        return false;
    }
    [
        "remember ",
        "forget ",
        "update memory.md",
        "edit memory.md",
        "append to memory.md",
        "replace memory.md",
        "clear memory.md",
        "save to memory.md",
        "update your memory",
        "edit your memory",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

pub(crate) fn can_write_job(job: &Job) -> bool {
    !job.scheduled
        && job.watch_parent.is_none()
        && job.edit_of.is_none()
        && job.mcp_ticket.is_none()
}

pub(crate) fn claim(text: &str) -> bool {
    let text = text.to_lowercase().replace('’', "'");
    [
        "i'll remember",
        "i will remember",
        "saved to memory",
        "saved in memory",
        "saved to channel memory",
        "saved in channel memory",
        "saved this to memory",
        "saved that to memory",
        "i've remembered",
        "i updated memory",
        "memory.md updated",
    ]
    .iter()
    .any(|s| text.contains(s))
}

pub(crate) async fn lock_workspace(app: &App, db: &mut PgConnection) -> Result<()> {
    sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 AND active FOR SHARE")
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Denied)?;
    Ok(())
}

pub(crate) async fn lock_channel(
    app: &App,
    db: &mut PgConnection,
    channel: &str,
    revision: i64,
) -> Result<()> {
    sqlx::query(
        "SELECT 1 FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3
                 AND scope_revision=$4 AND active FOR SHARE",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .bind(revision)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Denied)?;
    Ok(())
}

pub(crate) async fn job_document(app: &App, job: &Job) -> Result<(Scope, Document)> {
    let scope = Scope::channel(app, &job.channel)?;
    if job.team_id != app.config.team_id || job.generation != app.config.generation {
        return Err(Error::Denied);
    }
    crate::policy::verify_audience(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    crate::queue::live_workspace(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    let mut tx = app.db.begin().await?;
    lock_workspace(app, &mut tx).await?;
    lock_channel(app, &mut tx, &job.channel, job.scope_revision).await?;
    let doc = scope.read(app, &mut tx).await?;
    tx.commit().await?;
    Ok((scope, doc))
}

pub(crate) async fn cleanup(app: &App) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM memory_dm_receipts WHERE expires_at <= clock_timestamp()")
        .execute(&app.db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
