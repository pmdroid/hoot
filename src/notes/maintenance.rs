use super::*;
use crate::worker::NoteMaintenance;
use chrono::Duration;

/// In-memory only. After restart, admit the original run and restrictions
/// again to recover a pending ticket. Consumed receipts cannot be reclaimed.
#[derive(Clone)]
pub(crate) struct Ticket {
    key: Vec<u8>,
    operation: Vec<u8>,
    path: String,
    source: Source,
    lease: Option<Uuid>,
}

/// The worker supplies distilled facts only. Never pass a conversation,
/// provider response, credential or unfiltered model output.
pub(crate) struct Draft {
    pub title: String,
    pub markdown: String,
    pub expected: Option<(Uuid, i64)>,
    pub expires_at: DateTime<Utc>,
}

impl Draft {
    pub(super) fn valid(&self) -> bool {
        !self.title.trim().is_empty()
            && self.title.len() <= 96
            && self
                .title
                .chars()
                .all(|c| c.is_alphanumeric() || " .,-_()/".contains(c))
            && !self.markdown.trim().is_empty()
            && self.markdown.len() <= 4096
            && self.markdown.lines().count() <= 32
            && !self.markdown.chars().any(|c| c.is_control() && c != '\n')
            && [&self.markdown, &self.title].iter().all(|s| {
                let lower = s.to_lowercase();
                ![
                    "xoxb-",
                    "xoxp-",
                    "xapp-",
                    "ghp_",
                    "github_pat_",
                    "sk-proj-",
                    "sk-or-",
                    "authorization:",
                    "ghs_",
                    "gho_",
                    "api_key=",
                    "api-key:",
                    "bearer ",
                    "private key",
                    "password=",
                    "token=",
                    "<@",
                    "user:",
                    "assistant:",
                ]
                .iter()
                .any(|pattern| lower.contains(pattern))
            })
    }
}

async fn lock(db: &mut PgConnection, key: &[u8]) -> Result<()> {
    sqlx::query("INSERT INTO note_scopes(scope) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(key)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT 1 FROM note_scopes WHERE scope=$1 FOR UPDATE")
        .bind(key)
        .fetch_one(db)
        .await?;
    Ok(())
}

impl NoteMaintenance {
    pub(crate) async fn admit(
        &self,
        app: &App,
        audience: &Audience<'_>,
        path: &str,
        source: Source,
    ) -> Result<Ticket> {
        if !valid_path(path) {
            return Err(Error::Invalid);
        }
        audience.verify(app).await?;
        let key = audience.scope.key(&app.config)?;
        let operation = crypto::tag(&app.config, ("operation", &key, source.run, path))?;
        let mut tx = app.db.begin().await?;
        lock(&mut tx, &key).await?;
        let w = audience.live(app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        if !audience.permits(app, &w, std::slice::from_ref(&source), now) {
            return Err(Error::Denied);
        }
        let deadline = source
            .expires_at
            .min(source.verified_at + Duration::hours(24));
        let restrictions = crypto::tag(&app.config, ("restrictions", &source))?;
        let inserted = sqlx::query(
            "INSERT INTO note_operations(scope,operation,expires_at,restrictions)
            SELECT scope,$2,$3,$5 FROM note_scopes WHERE scope=$1 AND purged_at<$4 AND $3>clock_timestamp()
            ON CONFLICT(scope,operation) DO UPDATE SET consumed=false
            WHERE NOT note_operations.consumed AND note_operations.restrictions=excluded.restrictions",
        )
            .bind(&key).bind(&operation).bind(deadline).bind(source.verified_at).bind(restrictions).execute(&mut *tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        tx.commit().await?;
        Ok(Ticket {
            key,
            operation,
            path: path.into(),
            source,
            lease: None,
        })
    }

    pub(crate) async fn reserve_call(
        &self,
        app: &App,
        audience: &Audience<'_>,
        source: &Source,
        token: Uuid,
        root: &str,
    ) -> Result<()> {
        audience.verify(app).await?;
        let mut tx = app.db.begin().await?;
        let key = audience.scope.key(&app.config)?;
        lock(&mut tx, &key).await?;
        let w = audience.live(app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        if !audience.permits(app, &w, std::slice::from_ref(source), now) {
            return Err(Error::Denied);
        }
        let request = policy::Request {
            operation: Operation::ModelInput,
            root,
            pinned: audience.pinned,
            run_id: Some(source.run),
            ..policy::Request::activation(&w, audience.actor, &w.channel)
        };
        let decision = app.policy.decide(&w, &request);
        if !decision.allowed || decision.revision != w.scope_revision {
            return Err(Error::Denied);
        }
        // Spend the single model call durably. A crash after this point must
        // never replay a possibly billed request, even for a different path.
        let reserved = sqlx::query(
            "UPDATE queue_runs SET learn_pending=false
            WHERE id=$1 AND token=$2 AND stage='sent' AND learn_pending
              AND lease_until>clock_timestamp() AND expires_at>clock_timestamp()
              AND received_at + interval '24 hours' > clock_timestamp()
              AND EXISTS (SELECT 1 FROM note_scopes WHERE scope=$3 AND purged_at<$4)",
        )
        .bind(source.run)
        .bind(token)
        .bind(&key)
        .bind(source.verified_at)
        .execute(&mut *tx)
        .await?;
        if reserved.rows_affected() != 1 {
            return Err(Error::Denied);
        }
        tx.commit().await?;

        Ok(())
    }

    pub(crate) async fn admit_claim(
        &self,
        app: &App,
        audience: &Audience<'_>,
        path: &str,
        source: Source,
        token: Uuid,
    ) -> Result<Ticket> {
        let mut ticket = self.admit(app, audience, path, source).await?;
        ticket.lease = Some(token);
        Ok(ticket)
    }

    pub(crate) async fn publish(
        &self,
        app: &App,
        audience: &Audience<'_>,
        ticket: &Ticket,
        draft: Draft,
    ) -> Result<(Uuid, i64)> {
        if !draft.valid() || !valid_path(&ticket.path) {
            return Err(Error::Invalid);
        }
        audience.verify(app).await?;
        let key = audience.scope.key(&app.config)?;
        if key != ticket.key
            || ticket.operation
                != crypto::tag(
                    &app.config,
                    ("operation", &key, ticket.source.run, &ticket.path),
                )?
        {
            return Err(Error::Denied);
        }
        let mut tx = app.db.begin().await?;
        lock(&mut tx, &key).await?;
        let consumed = sqlx::query(
            "UPDATE note_operations SET consumed=true
            WHERE scope=$1 AND operation=$2 AND NOT consumed AND expires_at>clock_timestamp() AND restrictions=$3",
        )
            .bind(&key).bind(&ticket.operation).bind(crypto::tag(&app.config, ("restrictions",&ticket.source))?).execute(&mut *tx).await?;
        if consumed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        let files = load(app, &mut tx, &key).await?;
        let full = files.len() >= MAX_FILES;
        let old = files.into_iter().find(|f| f.path == ticket.path);
        let w = audience.live(app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        if old
            .as_ref()
            .is_some_and(|f| !audience.permits(app, &w, &f.current.sources, now))
        {
            return Err(Error::Denied);
        }
        if old.as_ref().map(|f| (f.id, f.current.revision)) != draft.expected
            || (old.is_none() && full)
        {
            return Err(Error::Conflict);
        }
        let mut sources = vec![ticket.source.clone()];
        let mut history = Vec::new();
        let mut expires_at = draft.expires_at.min(ticket.source.expires_at);
        let (id, revision, learned_at) = if let Some(f) = old {
            // Carry every restriction forward even when its revision ages out.
            for s in &f.current.sources {
                if !sources.contains(s) {
                    sources.push(s.clone())
                }
            }
            expires_at = expires_at.min(f.current.expires_at);
            let revision = f.current.revision + 1;
            history.push(f.current);
            history.extend(f.history.into_iter().take(MAX_HISTORY - 1));
            (f.id, revision, f.learned_at)
        } else {
            (Uuid::new_v4(), 1, now)
        };
        if sources.len() > 64 || expires_at <= now || !audience.permits(app, &w, &sources, now) {
            return Err(Error::Denied);
        }
        let file = File {
            id,
            path: ticket.path.clone(),
            learned_at,
            history,
            current: Version {
                revision,
                title: draft.title,
                markdown: draft.markdown,
                sources,
                updated_at: now,
                expires_at,
            },
        };
        let row = crypto::Row::seal(&app.config, &key, &file)?;
        let written = sqlx::query(
            "INSERT INTO note_files(scope,id,revision,expires_at,sealed)
            SELECT $1,$2,$3,$4,$5 WHERE $4>clock_timestamp()
            ON CONFLICT(scope,id) DO UPDATE SET revision=excluded.revision,expires_at=excluded.expires_at,sealed=excluded.sealed
            WHERE note_files.revision=excluded.revision-1",
        )
            .bind(&key).bind(id).bind(revision).bind(expires_at).bind(row.sealed).execute(&mut *tx).await?;
        if written.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        if let Some(token) = ticket.lease {
            let owned = sqlx::query(
                "UPDATE queue_runs SET token=NULL, lease_until=NULL
                WHERE id=$1 AND token=$2 AND stage='sent' AND NOT learn_pending
                  AND lease_until>clock_timestamp() AND expires_at>clock_timestamp()",
            )
            .bind(ticket.source.run)
            .bind(token)
            .execute(&mut *tx)
            .await?;
            if owned.rows_affected() != 1 {
                return Err(Error::Denied);
            }
        }
        tx.commit().await?;
        Ok((id, revision))
    }
}

/// Internal privacy invalidation works even after membership or access is lost.
/// Fence the whole scope, including pending work and previously issued retries.
pub(crate) async fn purge(app: &App, scope: &Scope) -> Result<()> {
    let key = scope.key(&app.config)?;
    let mut tx = app.db.begin().await?;
    lock(&mut tx, &key).await?;
    sqlx::query("UPDATE note_scopes SET purged_at=clock_timestamp() WHERE scope=$1")
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    for sql in [
        "DELETE FROM note_files WHERE scope=$1",
        "DELETE FROM note_operations WHERE scope=$1",
    ] {
        sqlx::query(sql).bind(&key).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
