//! Only a final Slack receipt can append. The queue thread row serializes
//! confirmation, forgetting and checkpoint publication across replicas.
use crate::{App, Job, Turn};
use anyhow::{Result, anyhow, ensure};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;
use zeroize::Zeroizing;

macro_rules! authorized {
    ($query:literal) => {
        concat!(
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/queue/access.sql")),
            " ",
            $query
        )
    };
}

pub(crate) mod project;
pub(crate) mod rekey;
#[derive(Clone, Serialize, FromRow, PartialEq)]
struct Scope {
    team_id: String,
    generation: i64,
    channel: String,
    root: String,
    scope_revision: i64,
    access_scope: Value,
}

impl Scope {
    // Keep revision-bound turns out of unpinned reads (compaction and
    // project citations). The third component is authenticated as AAD.
    fn restricted(&self, audience: &str) -> Result<Value> {
        let mut scope = self.access_scope.clone();
        scope
            .as_array_mut()
            .ok_or_else(|| anyhow!("invalid thread scope"))?
            .push(Value::String(audience.to_owned()));
        Ok(scope)
    }

    /// The audience of turns saved before 0102 that used MEMORY.md. New turns
    /// need no separate audience. Remove it with the last such turn.
    fn channel_memory(&self) -> Result<Value> {
        self.restricted("channel-memory-v1")
    }

    fn requester(&self, app: &App, actor: &str) -> Result<Value> {
        use hmac::Mac;
        // A stored audience is a lookup identifier, so it is derived from the
        // index key and its ID. Both stay the same across a key rotation.
        let index = app.config.index_key();
        let mut mac = index.mac();
        mac.update(&self.aad_for(index.id(), ("requester", actor))?);
        self.restricted(&format!("{:x}", mac.finalize().into_bytes()))
    }

    /// Every pin names this channel's own MEMORY.md. Anyone who can read the
    /// thread can read that document too.
    fn channel_pins(&self, app: &App, pins: &[(Uuid, i64)]) -> bool {
        crate::notes::Scope::channel(app, &self.channel)
            .is_ok_and(|doc| pins.iter().all(|pin| doc.pin(pin.1) == *pin))
    }

    /// Associated data for a value sealed under the current key.
    fn aad(&self, app: &App, identity: impl Serialize) -> Result<Vec<u8>> {
        self.aad_for(&app.config.key_id, identity)
    }

    fn aad_for(&self, key_id: &str, identity: impl Serialize) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "hoot/thread/v1",
            key_id,
            self,
            identity,
        ))?)
    }

    /// Open a value whose associated data names the key that sealed it and
    /// say which key that was. No key ID is stored, so the current key is
    /// tried first, then older keys in order.
    fn open_with<'a>(
        &self,
        config: &'a crate::Config,
        identity: impl Serialize,
        sealed: &[u8],
    ) -> Result<(&'a str, Zeroizing<Vec<u8>>)> {
        ensure!(sealed.len() >= 24, "invalid history");
        for key in config.opening_keys() {
            if let Some(bytes) = key.open_joined(&self.aad_for(key.id(), &identity)?, sealed) {
                return Ok((key.id(), bytes));
            }
        }
        Err(anyhow!("history authentication failed"))
    }

    fn open(
        &self,
        app: &App,
        identity: impl Serialize,
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        Ok(self.open_with(&app.config, identity, sealed)?.1)
    }
}

pub(super) fn seal(app: &App, aad: &[u8], msg: &[u8]) -> Result<Vec<u8>> {
    app.config
        .sealing_key()
        .seal_joined(aad, msg)
        .map_err(|_| anyhow!("history encryption failed"))
}

/// Open a value whose associated data does not name a key. Any configured key
/// may have sealed it.
pub(super) fn open(app: &App, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    Ok(open_with(&app.config, aad, sealed)?.1)
}

fn open_with<'a>(
    config: &'a crate::Config,
    aad: &[u8],
    sealed: &[u8],
) -> Result<(&'a str, Zeroizing<Vec<u8>>)> {
    ensure!(sealed.len() >= 24, "invalid history");
    config
        .opening_keys()
        .find_map(|key| Some((key.id(), key.open_joined(aad, sealed)?)))
        .ok_or_else(|| anyhow!("history authentication failed"))
}

#[derive(FromRow)]
struct Source {
    id: Uuid,
    #[sqlx(flatten)]
    scope: Scope,
    reply_seq: i64,
    actor: String,
    ts: String,
    reply_ts: String,
    text: String,
    answer: String,
    #[sqlx(json)]
    recalled: Vec<(Uuid, i64)>,
    exchange: Option<Vec<u8>>,
    expires_at: DateTime<Utc>,
}

/// What the attempt read from connected apps, sealed until Slack confirms
/// the answer. Without a confirmation it is never read again.
pub(super) fn seal_exchange(app: &App, job: &Job) -> Result<Option<Vec<u8>>> {
    let exchange = job.exchange.lock().unwrap();
    if exchange.is_empty() {
        return Ok(None);
    }
    let bytes = Zeroizing::new(serde_json::to_vec(&*exchange)?);
    crate::visuals::seal(&app.config, job.id, "thread_exchange", &bytes).map(Some)
}

fn open_exchange(
    app: &App,
    id: Uuid,
    sealed: Option<&[u8]>,
) -> Vec<rig_agent::completion::Message> {
    let Some(sealed) = sealed else {
        return Vec::new();
    };
    // The answer stands without it, so a lost copy never blocks the turn.
    crate::visuals::open_unlabelled(&app.config, id, "thread_exchange", sealed)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&Zeroizing::new(bytes)).ok())
        .unwrap_or_else(|| {
            tracing::warn!(event = "thread.exchange", outcome = "unreadable");
            Vec::new()
        })
}

/// An approved or cancelled action as a turn of its thread: the question that
/// led to it, what the run read, and the host's own record of the outcome.
/// What Hoot wrote under the private card comes back apart.
async fn decided(
    app: &App,
    db: &mut PgConnection,
    id: Uuid,
) -> Result<Option<(Source, Option<String>)>> {
    #[derive(FromRow)]
    struct Decided {
        #[sqlx(flatten)]
        source: Source,
        #[sqlx(json)]
        outcome: crate::actions::Outcome,
        action: Value,
        continuation_reply: Option<Vec<u8>>,
    }
    // A later card of the same question keeps its own time, so both fit.
    let row = sqlx::query_as::<_, Decided>(authorized!(
        "SELECT r.id,r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.access_scope,
                r.reply_seq,o.actor,CASE WHEN o.id=r.edit_of THEN o.ts ELSE r.edit_ts END AS ts,
                r.reply_ts,o.text,'' AS answer,o.recalled||r.recalled AS recalled,r.exchange,
                r.expires_at,r.edit_outcome AS outcome,p.proposal->'action' AS action,
                r.continuation_reply
         FROM authorized_thread_runs r
         JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
         JOIN queue_runs p ON p.id=r.edit_of
         JOIN LATERAL (WITH RECURSIVE chain AS (
              SELECT q.* FROM queue_runs q WHERE q.id=p.id
              UNION ALL SELECT q.* FROM queue_runs q JOIN chain c ON q.id=c.edit_of
            ) SELECT * FROM chain WHERE edit_of IS NULL) o ON true
         WHERE r.id=$1 AND r.team_id=$2 AND r.generation=$3 AND r.stage='sent'
           AND r.edit_outcome IS NOT NULL AND r.actor=o.actor
           AND o.cutoff>t.forgotten_through AND r.cutoff>t.forgotten_through
           AND o.admitted AND o.watch_parent IS NULL AND NOT o.scheduled
           AND r.expires_at>clock_timestamp()
         FOR UPDATE OF t"
    ))
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *db)
    .await?;
    let Some(mut row) = row else { return Ok(None) };
    let Some(answer) = crate::actions::remembered(&row.action, &row.outcome, &row.source.actor)
    else {
        return Ok(None);
    };
    row.source.answer = answer;
    let private = row
        .continuation_reply
        .and_then(|sealed| {
            crate::visuals::open_unlabelled(&app.config, id, "approved_reply", &sealed).ok()
        })
        .and_then(|bytes| String::from_utf8(bytes).ok());
    Ok(Some((row.source, private)))
}

pub(super) async fn append(app: &App, db: &mut PgConnection, id: Uuid) -> Result<()> {
    let source = sqlx::query_as::<_, Source>(authorized!(
        "SELECT r.id,r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.access_scope,
                r.reply_seq,r.actor,r.ts,r.reply_ts,r.text,r.answer,r.recalled,r.exchange,r.expires_at
         FROM authorized_thread_runs r
         JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
         WHERE r.id=$1 AND r.team_id=$2 AND r.generation=$3 AND r.stage='sent'
           AND r.cutoff>t.forgotten_through AND r.admitted AND r.watch_parent IS NULL
           AND btrim(r.answer)<>'' AND btrim(r.reply_ts)<>''
           AND r.proposal IS NULL AND r.edit_of IS NULL
           AND r.ts NOT LIKE 'button:%' AND coalesce(r.legacy_history_until,r.expires_at)>clock_timestamp()
         FOR UPDATE OF t"))
        .bind(id)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_optional(&mut *db).await?;
    let (mut row, private) = match source {
        Some(row) => (row, None),
        None => match decided(app, &mut *db, id).await? {
            Some(decided) => decided,
            None => return Ok(()),
        },
    };
    // Unknown, mixed and private pins keep the requester boundary.
    let unpinned = row.scope.channel_pins(app, &row.recalled);
    if !unpinned {
        row.scope.access_scope = row.scope.requester(app, &row.actor)?;
    }
    let turn = Turn {
        ts: row.ts,
        reply_ts: row.reply_ts,
        actor: row.actor,
        question: row.text,
        answer: row.answer,
        tools: open_exchange(app, id, row.exchange.as_deref()),
        private,
    };
    let ts = turn.ts.clone();
    let aad = row.scope.aad(app, ("turn", id, row.reply_seq, &ts))?;
    let payload = if unpinned {
        serde_json::to_vec(&turn)?
    } else {
        serde_json::to_vec(&(turn, row.recalled))?
    };
    let sealed = seal(app, &aad, &Zeroizing::new(payload))?;
    sqlx::query(
        "INSERT INTO thread_turns(team_id,generation,channel,root,scope_revision,
          seq,run_id,ts,access_scope,received_at,expires_at,legacy,sealed)
        SELECT team_id,generation,channel,root,scope_revision,reply_seq,id,$5,$2,received_at,
          CASE WHEN legacy_history_until IS NOT NULL THEN legacy_history_until
               WHEN $3=1 THEN expires_at
               ELSE received_at+nullif($3,0)*interval '24 hours' END,
          legacy_history_until IS NOT NULL,$4 FROM queue_runs WHERE id=$1
        ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(row.scope.access_scope)
    .bind(app.config.threads.days)
    .bind(sealed)
    .bind(&ts)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE queue_runs SET exchange=NULL WHERE id=$1 AND exchange IS NOT NULL")
        .bind(id)
        .execute(&mut *db)
        .await?;
    if !unpinned {
        return Ok(());
    }
    sqlx::query(
        "UPDATE queue_threads t SET summary_run=$1 FROM queue_runs r
        WHERE r.id=$1 AND r.legacy_history_until IS NULL
          AND EXISTS (SELECT FROM thread_turns h WHERE h.run_id=r.id)
          AND EXISTS (SELECT FROM thread_turns h WHERE
            (h.team_id,h.generation,h.channel,h.root,h.scope_revision)=
            (r.team_id,r.generation,r.channel,r.root,r.scope_revision)
            AND h.access_scope=(SELECT access_scope FROM thread_turns WHERE run_id=r.id) AND h.seq<r.reply_seq AND h.seq>coalesce(t.checkpoint_seq,0))
          AND NOT t.muted AND (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=
          (r.team_id,r.generation,r.channel,r.root,r.scope_revision)",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Finish migration under the installation key before starting any worker.
/// Policy changes can shorten deadlines, never extend an existing promise.
pub async fn prepare(app: &App) -> Result<()> {
    loop {
        let mut tx = app.db.begin().await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM queue_runs WHERE team_id=$1 AND generation=$2
            AND legacy_history_until IS NOT NULL ORDER BY id LIMIT 50 FOR UPDATE",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_all(&mut *tx)
        .await?;
        if ids.is_empty() {
            break;
        }
        for id in &ids {
            append(app, &mut tx, *id).await?;
        }
        sqlx::query("UPDATE queue_runs SET legacy_history_until=NULL WHERE id=ANY($1)")
            .bind(ids)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    sqlx::query(
        "UPDATE thread_turns SET expires_at=received_at+$2::int*interval '24 hours'
       WHERE team_id=$1 AND NOT legacy AND $2>0 AND
       (expires_at IS NULL OR expires_at>received_at+$2::int*interval '24 hours')",
    )
    .bind(&app.config.team_id)
    .bind(app.config.threads.days)
    .execute(&app.db)
    .await?;
    sqlx::query("UPDATE queue_threads SET project_until=project_started+$2::int*interval '24 hours' WHERE team_id=$1 AND project_state IS NOT NULL AND $2>0 AND
    (project_until IS NULL OR project_until>project_started+$2::int*interval '24 hours')")
    .bind(&app.config.team_id).bind(app.config.threads.days).execute(&app.db).await?;
    purge(app).await
}

pub async fn purge(app: &App) -> Result<()> {
    project::purge(app).await?;
    sqlx::query(authorized!("DELETE FROM thread_turns h WHERE h.team_id=$1 AND
        (h.expires_at<=clock_timestamp() OR NOT EXISTS (
          SELECT FROM thread_access a WHERE (a.team_id,a.generation,a.channel,a.scope_revision,a.access_scope)
          =(h.team_id,h.generation,h.channel,h.scope_revision,h.access_scope - 2)))"))
        .bind(&app.config.team_id).execute(&app.db).await?;
    Ok(())
}

#[derive(FromRow)]
struct Live {
    #[sqlx(flatten)]
    scope: Scope,
    cutoff: i64,
    history_version: Uuid,
    checkpoint_seq: Option<i64>,
    checkpoint_format: Option<i32>,
    checkpoint: Option<Vec<u8>>,
    checkpoint_until: Option<DateTime<Utc>>,
    checkpoint_scope: Option<Value>,
}

async fn live(app: &App, job: &Job, db: &mut PgConnection) -> Result<Live> {
    ensure!(
        job.team_id == app.config.team_id && job.generation == app.config.generation,
        "wrong installation"
    );
    let query = authorized!("SELECT t.*,r.access_scope,CASE WHEN r.stage='sent' THEN r.reply_seq+1 ELSE r.cutoff END AS cutoff
        FROM authorized_thread_runs r JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
        WHERE r.id=$1 AND r.token=$2 AND r.team_id=$3 AND r.generation=$4 AND r.channel=$5
          AND r.root=$6 AND r.scope_revision=$7 AND r.grants=$8 AND r.actor=$9 AND r.ts=$10
          AND r.admitted AND ((r.stage='read' AND (r.mention OR NOT t.muted))
              OR (r.stage='sent' AND t.summary_token=$2 AND NOT t.muted
                 AND t.summary_until>clock_timestamp()
                 AND EXISTS(SELECT FROM thread_turns WHERE run_id=r.id AND (expires_at IS NULL OR expires_at>clock_timestamp())))) AND r.stage=$11
          AND r.cutoff>t.forgotten_through AND r.expires_at>clock_timestamp() AND r.lease_until>clock_timestamp()
        FOR UPDATE OF t");
    Ok(sqlx::query_as(query)
        .bind(job.id)
        .bind(job.token)
        .bind(&job.team_id)
        .bind(job.generation)
        .bind(&job.channel)
        .bind(&job.root)
        .bind(job.scope_revision)
        .bind(&job.grants)
        .bind(&job.actor)
        .bind(&job.ts)
        .bind(job.stage.as_str())
        .fetch_one(db)
        .await?)
}

#[derive(FromRow)]
struct Stored {
    seq: i64,
    run_id: Uuid,
    ts: String,
    sealed: Vec<u8>,
    access_scope: Value,
}

pub struct Checkpoint {
    pub through: i64,
    pub bytes: Vec<u8>,
}

/// A page is also an opaque compare-and-swap token. Fetch preceding pages
/// with before=the first sequence. Never combine different versions.
pub struct Page {
    restricted: bool,
    scope: Scope,
    version: Uuid,
    cutoff: i64,
    boundary: Option<DateTime<Utc>>,
    pub root: Option<Turn>,
    pub forgotten: bool,
    pub project: Option<Value>,
    pub gap: bool,
    pub turns: Vec<(i64, Turn)>,
    pub checkpoint: Option<Checkpoint>,
}

impl Page {
    pub fn version(&self) -> Uuid {
        self.version
    }
    pub fn cutoff(&self) -> i64 {
        self.cutoff
    }
}

pub(super) async fn recent(app: &App, job: &Job, limit: i64) -> Result<Vec<(i64, Turn)>> {
    Ok(read(app, job, None, limit, None).await?.turns)
}

/// Request a positive checkpoint format to load a compatible checkpoint.
pub async fn read(
    app: &App,
    job: &Job,
    before: Option<i64>,
    limit: i64,
    format: Option<i32>,
) -> Result<Page> {
    ensure!(
        (1..=50).contains(&limit) && format.is_none_or(|v| v > 0),
        "invalid history window"
    );
    let mut tx = app.db.begin().await?;
    let state = live(app, job, &mut tx).await?;
    let s = &state.scope;
    let end = before.unwrap_or(state.cutoff).min(state.cutoff);
    let background = job.stage == crate::Stage::Sent;
    let private = if background {
        None
    } else {
        Some(s.requester(app, &job.actor)?)
    };
    let channel_memory = (!background).then(|| s.channel_memory()).transpose()?;
    let boundary: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT min(expires_at) FROM thread_turns
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
         AND seq<$6 AND access_scope IN ($7,$8,$9) AND expires_at>clock_timestamp()",
    )
    .bind(&s.team_id)
    .bind(s.generation)
    .bind(&s.channel)
    .bind(&s.root)
    .bind(s.scope_revision)
    .bind(end)
    .bind(&s.access_scope)
    .bind(&private)
    .bind(&channel_memory)
    .fetch_one(&mut *tx)
    .await?;
    let forgotten:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM queue_threads WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND forgotten_through>0)")
        .bind(&s.team_id).bind(s.generation).bind(&s.channel).bind(&s.root).fetch_one(&mut *tx).await?;
    let after = if background
        && state.checkpoint_format == format
        && state.checkpoint_scope.as_ref() == Some(&s.access_scope)
    {
        state.checkpoint_seq.unwrap_or_default()
    } else {
        0
    };
    let prompt = !background && format.is_some();
    let mut rows = sqlx::query_as::<_, Stored>(
        "SELECT seq,run_id,ts,sealed,access_scope FROM thread_turns
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
           AND access_scope IN ($6,$11,$12) AND seq<$7 AND (expires_at IS NULL OR expires_at>clock_timestamp())
         AND seq>$9 ORDER BY CASE WHEN $10 THEN seq ELSE -seq END LIMIT $8",
    )
    .bind(&s.team_id)
    .bind(s.generation)
    .bind(&s.channel)
    .bind(&s.root)
    .bind(s.scope_revision)
    .bind(&s.access_scope)
    .bind(end)
    .bind(if background {
        64
    } else {
        limit + i64::from(prompt)
    })
    .bind(after)
    .bind(background)
    .bind(&private)
    .bind(&channel_memory)
    .fetch_all(&mut *tx)
    .await?;
    // The extra row only detects a gap and is popped below. It cannot
    // supply the root when the first exchange sits just outside the window.
    let root = if prompt && !rows.iter().take(limit as usize).any(|r| r.ts == s.root) {
        sqlx::query_as::<_,Stored>("SELECT seq,run_id,ts,sealed,access_scope FROM thread_turns
            WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
            AND ts=root AND access_scope IN ($6,$8,$9) AND seq<$7 AND (expires_at IS NULL OR expires_at>clock_timestamp())")
            .bind(&s.team_id).bind(s.generation).bind(&s.channel).bind(&s.root).bind(s.scope_revision)
            .bind(&s.access_scope).bind(end).bind(&private).bind(&channel_memory).fetch_optional(&mut *tx).await?
    } else {
        None
    };
    let mut invalid = state.checkpoint_seq.is_some() && state.checkpoint_format != format;
    let checkpoint = if let (Some(v), Some(through), Some(bytes)) =
        (format, state.checkpoint_seq, state.checkpoint)
        && state.checkpoint_format == Some(v)
        && through < end
        && state.checkpoint_scope.as_ref() == Some(&s.access_scope)
        && sqlx::query_scalar::<_, bool>("SELECT coalesce($1::timestamptz>clock_timestamp(),true)")
            .bind(state.checkpoint_until)
            .fetch_one(&mut *tx)
            .await?
    {
        let identity = (
            "checkpoint",
            state.history_version,
            v,
            through,
            state.checkpoint_until,
        );
        match s.open(app, identity, &bytes) {
            Ok(raw) => Some(Checkpoint {
                through,
                bytes: raw.to_vec(),
            }),
            Err(_) if prompt => {
                invalid = true;
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let gap = prompt
        && rows.len() > limit as usize
        && rows
            .pop()
            .is_some_and(|r| checkpoint.as_ref().is_none_or(|c| c.through < r.seq));
    let project = if prompt {
        project::context(app, &mut tx, &state.scope, state.history_version).await?
    } else {
        None
    };
    // Older binaries skipped non-learnable replies. A still-live, final
    // delivery receipt can supply the latest pair without trusting Slack
    // bot text. Never revive an expired turn or cross a forget boundary.
    let fallback = if prompt && before.is_none() && !forgotten && job.ts != job.root {
        sqlx::query_as::<_, Source>(authorized!(
            "SELECT r.id,r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.access_scope,
                r.reply_seq,r.actor,r.ts,r.reply_ts,r.text,r.answer,r.recalled,r.exchange,r.expires_at
             FROM authorized_thread_runs r
             WHERE (r.team_id,r.generation,r.channel,r.root,r.scope_revision)=($1,$2,$3,$4,$5)
             AND r.reply_seq<$6 AND r.reply_seq>$7 AND r.actor=$8 AND r.stage='sent'
             AND r.admitted AND r.watch_parent IS NULL AND r.proposal IS NULL AND r.edit_of IS NULL
             AND r.ts NOT LIKE 'button:%' AND r.expires_at>clock_timestamp()
             AND btrim(r.answer)<>'' AND btrim(r.reply_ts)<>''
             AND NOT EXISTS(SELECT FROM thread_turns h WHERE h.run_id=r.id)
             ORDER BY r.reply_seq DESC LIMIT 1"
        ))
        .bind(&s.team_id)
        .bind(s.generation)
        .bind(&s.channel)
        .bind(&s.root)
        .bind(s.scope_revision)
        .bind(end)
        .bind(rows.first().map_or(0, |row| row.seq))
        .bind(&job.actor)
        .fetch_optional(&mut *tx)
        .await?
    } else {
        None
    };
    let boundary = boundary
        .into_iter()
        .chain(project.as_ref().and_then(|(_, until)| *until))
        .chain(fallback.as_ref().map(|row| row.expires_at))
        .min();
    if prompt
        && (fallback.is_some()
            || project.is_some()
            || !rows.is_empty()
            || checkpoint.is_some()
            || root.is_some())
    {
        sqlx::query(
            "UPDATE queue_runs r SET evidence_epoch=t.evidence_epoch,evidence_until=$3
            FROM queue_threads t WHERE t.history_version=$1 AND r.id=$2",
        )
        .bind(state.history_version)
        .bind(job.id)
        .bind(boundary)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let restricted = rows
        .iter()
        .chain(&root)
        .any(|r| r.access_scope != s.access_scope)
        || fallback.as_ref().is_some_and(|r| !r.recalled.is_empty());
    let visible = if restricted {
        crate::recall::current_pin(app, job).await
    } else {
        None
    };
    // Inherit revisions so a change before delivery also invalidates derivatives.
    let inherit = |pins: Vec<(Uuid, i64)>| {
        if !pins.iter().all(|pin| Some(*pin) == visible) {
            return false;
        }
        let mut used = job.recalled.lock().unwrap();
        for pin in pins {
            if !used.contains(&pin) {
                used.push(pin);
            }
        }
        true
    };
    let decode = |row: Stored| -> Result<Option<Turn>> {
        let scope = Scope {
            access_scope: row.access_scope,
            ..s.clone()
        };
        let bytes = scope.open(app, ("turn", row.run_id, row.seq, row.ts), &row.sealed)?;
        if scope.access_scope == s.access_scope {
            let turn: Turn = serde_json::from_slice(&bytes)?;
            return Ok(Some(turn.seen_by((!background).then_some(&job.actor))));
        }
        let (turn, pins): (Turn, Vec<(Uuid, i64)>) = serde_json::from_slice(&bytes)?;
        let channel_turn = Some(&scope.access_scope) == channel_memory.as_ref();
        // An ordinary edit of MEMORY.md keeps the thread.
        if !channel_turn && (turn.actor != job.actor || pins.is_empty() || !inherit(pins)) {
            return Ok(None);
        }
        Ok(Some(turn.seen_by((!background).then_some(&job.actor))))
    };
    let root = root.map(decode).transpose()?.flatten();
    if !background {
        rows.reverse();
    }
    let mut turns = Vec::new();
    for row in rows {
        let seq = row.seq;
        if let Some(turn) = decode(row)? {
            turns.push((seq, turn))
        } else {
            invalid = true;
        }
    }
    if let Some(row) = fallback
        && (s.channel_pins(app, &row.recalled) || inherit(row.recalled))
    {
        turns.push((
            row.reply_seq,
            Turn {
                ts: row.ts,
                reply_ts: row.reply_ts,
                actor: row.actor,
                question: row.text,
                answer: row.answer,
                tools: open_exchange(app, row.id, row.exchange.as_deref()),
                private: None,
            },
        ));
        if turns.len() > limit as usize {
            turns.remove(0);
        }
    }
    Ok(Page {
        restricted,
        scope: state.scope,
        version: state.history_version,
        cutoff: state.cutoff,
        boundary,
        forgotten,
        project: project.map(|(v, _)| v),
        gap: gap || invalid,
        root,
        turns,
        checkpoint,
    })
}

/// Publish only while all evidence from the snapshot is still live.
pub async fn publish(
    app: &App,
    job: &Job,
    page: &Page,
    through: i64,
    format: i32,
    bytes: &[u8],
) -> Result<bool> {
    ensure!(
        format > 0 && (1..=16384).contains(&bytes.len()),
        "invalid checkpoint"
    );
    let mut tx = app.db.begin().await?;
    let state = live(app, job, &mut tx).await?;
    if page.restricted
        || state.scope != page.scope
        || state.history_version != page.version
        || state.cutoff != page.cutoff
        || through >= state.cutoff
        || !page.turns.iter().any(|(seq, _)| *seq == through)
        || state.checkpoint_seq.is_some_and(|seq| seq > through)
        || state.checkpoint_format.is_some_and(|v| v > format)
    {
        return Ok(false);
    }
    let version = Uuid::new_v4();
    let aad = page
        .scope
        .aad(app, ("checkpoint", version, format, through, page.boundary))?;
    let sealed = seal(app, &aad, bytes)?;
    let changed = sqlx::query(
        "UPDATE queue_threads SET checkpoint=$2,checkpoint_format=$3,checkpoint_seq=$4,
        checkpoint_scope=$5,checkpoint_until=$6,history_version=$7
        WHERE history_version=$1 AND ($6 IS NULL OR $6>clock_timestamp())
        AND EXISTS (SELECT FROM queue_runs r JOIN thread_turns h
                    USING(team_id,generation,channel,root,scope_revision)
                    WHERE r.id=$8 AND r.token=$9 AND r.lease_until>clock_timestamp()
                      AND r.expires_at>clock_timestamp() AND h.seq=$4 AND h.access_scope=$5)",
    )
    .bind(page.version)
    .bind(sealed)
    .bind(format)
    .bind(through)
    .bind(&page.scope.access_scope)
    .bind(page.boundary)
    .bind(version)
    .bind(job.id)
    .bind(job.token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(changed.rows_affected() == 1)
}

/// Fence even runs admitted before this operation whose receipt is still pending.
pub async fn forget(app: &App, job: &Job) -> Result<()> {
    let mut tx = app.db.begin().await?;
    let state = live(app, job, &mut tx).await?;
    let s = &state.scope;
    erase(&mut tx, s, Some((&s.root, s.scope_revision))).await?;
    tx.commit().await?;
    Ok(())
}

/// Forget every thread of a channel, because an earlier answer or tool
/// result could repeat what was just removed from its MEMORY.md.
pub(crate) async fn forget_channel(app: &App, db: &mut PgConnection, channel: &str) -> Result<()> {
    let scope = Scope {
        team_id: app.config.team_id.clone(),
        generation: app.config.generation,
        channel: channel.into(),
        root: String::new(),
        scope_revision: 0,
        access_scope: Value::Null,
    };
    erase(db, &scope, None).await
}

/// One thread, or every thread of the channel.
async fn erase(db: &mut PgConnection, s: &Scope, thread: Option<(&str, i64)>) -> Result<()> {
    let (root, revision) = thread.unzip();
    for stmt in ["UPDATE queue_threads SET forgotten_through=seq,history_version=gen_random_uuid(),
        checkpoint=NULL,checkpoint_seq=NULL,checkpoint_scope=NULL,checkpoint_format=NULL,checkpoint_until=NULL,
        summary_run=NULL,project_version=gen_random_uuid(),project_data=NULL,project_state=NULL,
        project_scope=NULL,project_until=NULL,project_started=NULL,active_until='-infinity'
        WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=coalesce($4,root) AND scope_revision=coalesce($5,scope_revision)",
        "UPDATE queue_runs SET exchange=NULL WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=coalesce($4,root) AND scope_revision=coalesce($5,scope_revision) AND exchange IS NOT NULL",
        "DELETE FROM mcp_context c USING queue_runs r WHERE c.run_id=r.id AND r.team_id=$1 AND r.generation=$2 AND r.channel=$3 AND r.root=coalesce($4,r.root) AND r.scope_revision=coalesce($5,r.scope_revision)",
        "DELETE FROM thread_turns WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=coalesce($4,root) AND scope_revision=coalesce($5,scope_revision)"]{
        sqlx::query(stmt).bind(&s.team_id).bind(s.generation).bind(&s.channel).bind(root).bind(revision)
        .execute(&mut *db).await?;
    }
    Ok(())
}

/// Serialize maintenance per root. The sent row's lease also excludes the
/// independent Notes worker, which keeps its own pending bit.
pub(crate) async fn claim(app: &App) -> Result<Option<Job>> {
    let token = Uuid::new_v4();
    let mut tx = app.db.begin().await?;
    let job = sqlx::query_as::<_, Job>(
        "WITH candidate AS (
        SELECT r.id FROM queue_threads t JOIN queue_runs r ON r.id=t.summary_run
        WHERE t.team_id=$1 AND t.generation=$2 AND NOT t.muted
          AND r.stage='sent' AND r.expires_at>clock_timestamp()
          AND (t.summary_until IS NULL OR t.summary_until<=clock_timestamp())
          AND (r.lease_until IS NULL OR r.lease_until<=clock_timestamp())
        ORDER BY r.received_at LIMIT 1 FOR UPDATE OF t,r SKIP LOCKED)
        UPDATE queue_runs r SET token=$3,lease_until=least(expires_at,clock_timestamp()+interval '30 seconds')
        FROM candidate c WHERE r.id=c.id RETURNING r.*,r.expires_at AS deadline",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(token)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(j) = &job {
        sqlx::query("UPDATE queue_threads SET summary_token=$2,summary_until=clock_timestamp()+interval '30 seconds' WHERE summary_run=$1")
        .bind(j.id).bind(token).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(job)
}

pub(crate) async fn reserve(app: &App, job: &Job, page: &Page, through: i64) -> Result<bool> {
    let mut tx = app.db.begin().await?;
    let state = live(app, job, &mut tx).await?;
    ensure!(
        state.history_version == page.version
            && state.scope == page.scope
            && state.cutoff == page.cutoff,
        "stale summary"
    );
    let changed = sqlx::query(
        "UPDATE queue_threads SET summary_attempt=$2
        WHERE history_version=$1 AND summary_attempt<$2 AND summary_token=$3
        AND ($4::timestamptz IS NULL OR $4>clock_timestamp())",
    )
    .bind(page.version)
    .bind(through)
    .bind(job.token)
    .bind(page.boundary)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(changed.rows_affected() == 1)
}

pub(crate) async fn release(app: &App, job: &Job, more: bool) -> Result<()> {
    let mut tx = app.db.begin().await?;
    sqlx::query(
        "UPDATE queue_threads SET summary_token=NULL,summary_until=NULL,
        summary_run=CASE WHEN summary_run=$1 AND NOT $3 THEN NULL ELSE summary_run END
        WHERE summary_token=$2",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(more)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE queue_runs SET token=NULL,lease_until=NULL WHERE id=$1 AND token=$2 AND stage='sent'")
        .bind(job.id).bind(job.token).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod audience_tests {
    use super::*;

    #[tokio::test]
    async fn only_channel_pins_are_shared_with_the_thread() -> Result<()> {
        let app = crate::fixtures::offline_app();
        let scope = Scope {
            team_id: app.config.team_id.clone(),
            generation: app.config.generation,
            channel: "C1".into(),
            root: "100.000001".into(),
            scope_revision: 1,
            access_scope: serde_json::json!([[], {}]),
        };
        let channel = crate::notes::Scope::channel(&app, "C1").unwrap().pin(1);
        let foreign = crate::notes::Scope::channel(&app, "C2").unwrap().pin(1);
        assert!(scope.channel_pins(&app, &[]) && scope.channel_pins(&app, &[channel]));
        for pins in [
            vec![foreign],
            vec![channel, foreign],
            vec![(Uuid::nil(), 1)],
        ] {
            assert!(!scope.channel_pins(&app, &pins));
        }
        assert_ne!(scope.requester(&app, "U1")?, scope.requester(&app, "U2")?);
        Ok(())
    }
}
