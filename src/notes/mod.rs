//! A host-scoped Markdown document, not a collection of entries.
pub(crate) mod dashboard;
pub(crate) mod links;
mod personal;

pub(crate) use personal::direct_message;

use crate::{App, Job, Operation};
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

fn document_aad(
    config: &crate::Config,
    key_id: &str,
    scope_key: &[u8],
    revision: i64,
) -> Result<Vec<u8>> {
    tagged_with(config, ("document", key_id, scope_key, revision))
}

/// Open a stored document body and say which key opened it. The row records
/// no key ID, so the current key is tried first, then older keys in order.
pub(crate) fn open_document<'a>(
    config: &'a crate::Config,
    scope_key: &[u8],
    revision: i64,
    sealed: &[u8],
) -> Result<(&'a str, zeroize::Zeroizing<Vec<u8>>)> {
    for key in config.opening_keys() {
        let aad = document_aad(config, key.id(), scope_key, revision)?;
        if let Some(bytes) = key.open_joined(&aad, sealed) {
            return Ok((key.id(), bytes));
        }
    }
    Err(Error::Storage)
}

pub(crate) fn seal_document(
    config: &crate::Config,
    scope_key: &[u8],
    revision: i64,
    markdown: &[u8],
) -> Result<Vec<u8>> {
    let key = config.sealing_key();
    let aad = document_aad(config, key.id(), scope_key, revision)?;
    key.seal_joined(&aad, markdown).map_err(|_| Error::Storage)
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
        seal_document(&app.config, &self.key, revision, markdown.as_bytes())
    }

    fn open(&self, app: &App, revision: i64, sealed: &[u8]) -> Result<String> {
        let (_, bytes) = open_document(&app.config, &self.key, revision, sealed)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| Error::Storage)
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
        && requested(&job.text)
}

pub(crate) fn claim(text: &str) -> bool {
    let text = text.to_lowercase().replace('’', "'");
    [
        "i'll remember",
        "i will remember",
        "i've saved",
        "i saved",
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

pub(crate) async fn job_change(
    app: &App,
    job: &Job,
    revision: i64,
    change: Change<'_>,
) -> Result<(Scope, Document)> {
    if !can_write_job(job)
        || job.team_id != app.config.team_id
        || job.generation != app.config.generation
    {
        return Err(Error::Denied);
    }
    let scope = Scope::channel(app, &job.channel)?;
    crate::policy::verify_audience(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    let live = crate::queue::live_workspace(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    let request = crate::policy::Request::job(job, Operation::Configure);
    if !crate::policy::allow(app, &live, &request, &app.db)
        .await
        .map_err(|_| Error::Denied)?
    {
        return Err(Error::Denied);
    }
    let mut tx = app.db.begin().await?;
    lock_workspace(app, &mut tx).await?;
    lock_channel(app, &mut tx, &job.channel, job.scope_revision).await?;
    sqlx::query("SELECT 1 FROM queue_runs WHERE id=$1 AND token=$2 AND stage='read' AND admitted
        AND NOT project_reply AND lease_until>clock_timestamp() AND expires_at>clock_timestamp() AND actor=$3 AND channel=$4
        AND team_id=$5 AND generation=$6 AND scope_revision=$7 FOR SHARE")
        .bind(job.id).bind(job.token).bind(&job.actor).bind(&job.channel).bind(&job.team_id)
        .bind(job.generation).bind(job.scope_revision).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
    let document = scope.change(app, &mut tx, revision, change).await?;
    tx.commit().await?;
    Ok((scope, document))
}

pub(crate) async fn cleanup(app: &App) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM memory_dm_receipts WHERE expires_at <= clock_timestamp()")
        .execute(&app.db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
