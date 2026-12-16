//! Only a final Slack receipt can append. The queue thread row serializes
//! confirmation, forgetting and checkpoint publication across replicas.
use crate::{App, Job, Turn};
use anyhow::{Result, anyhow, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
};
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
    // A third, opaque component keeps recalled exchanges out of all exact
    // shared-scope reads (compaction, learning and project citations). Bind
    // the requester to this thread and authenticate the full scope as AAD.
    fn requester(&self, app: &App, actor: &str) -> Result<Value> {
        use hmac::{Hmac, Mac};
        let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(&app.config.key)?;
        mac.update(&self.aad(app, ("requester", actor))?);
        let mut scope = self.access_scope.clone();
        scope
            .as_array_mut()
            .ok_or_else(|| anyhow!("invalid thread scope"))?
            .push(Value::String(format!("{:x}", mac.finalize().into_bytes())));
        Ok(scope)
    }

    fn aad(&self, app: &App, identity: impl Serialize) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "hoot/thread/v1",
            &app.config.key_id,
            self,
            identity,
        ))?)
    }
}

pub(super) fn seal(app: &App, aad: &[u8], msg: &[u8]) -> Result<Vec<u8>> {
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let mut sealed = nonce.to_vec();
    sealed.extend(
        XChaCha20Poly1305::new((&app.config.key).into())
            .encrypt(&nonce, Payload { msg, aad })
            .map_err(|_| anyhow!("history encryption failed"))?,
    );
    Ok(sealed)
}

pub(super) fn open(app: &App, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let (nonce, msg) = sealed
        .split_at_checked(24)
        .ok_or_else(|| anyhow!("invalid history"))?;
    Ok(Zeroizing::new(
        XChaCha20Poly1305::new((&app.config.key).into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg, aad })
            .map_err(|_| anyhow!("history authentication failed"))?,
    ))
}

#[derive(FromRow)]
struct Source {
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
    expires_at: DateTime<Utc>,
}

pub(super) async fn append(app: &App, db: &mut PgConnection, id: Uuid) -> Result<()> {
    let source = sqlx::query_as::<_, Source>(authorized!(
        "SELECT r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.access_scope,
                r.reply_seq,r.actor,r.ts,r.reply_ts,r.text,r.answer,r.recalled,r.expires_at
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
    let Some(mut row) = source else { return Ok(()) };
    let shared = row.recalled.is_empty();
    if !shared {
        row.scope.access_scope = row.scope.requester(app, &row.actor)?;
    }
    let turn = Turn {
        ts: row.ts,
        reply_ts: row.reply_ts,
        actor: row.actor,
        question: row.text,
        answer: row.answer,
    };
    let aad = row.scope.aad(app, ("turn", id, row.reply_seq, &turn.ts))?;
    let payload = if shared {
        serde_json::to_vec(&turn)?
    } else {
        serde_json::to_vec(&(turn, row.recalled))?
    };
    let sealed = seal(app, &aad, &Zeroizing::new(payload))?;
    sqlx::query(
        "INSERT INTO thread_turns(team_id,generation,channel,root,scope_revision,
          seq,run_id,ts,access_scope,received_at,expires_at,legacy,sealed)
        SELECT team_id,generation,channel,root,scope_revision,reply_seq,id,ts,$2,received_at,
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
    .execute(&mut *db)
    .await?;
    if !shared {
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
    let boundary: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT min(expires_at) FROM thread_turns
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
         AND seq<$6 AND (access_scope=$7 OR access_scope=$8) AND expires_at>clock_timestamp()",
    )
    .bind(&s.team_id)
    .bind(s.generation)
    .bind(&s.channel)
    .bind(&s.root)
    .bind(s.scope_revision)
    .bind(end)
    .bind(&s.access_scope)
    .bind(&private)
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
           AND (access_scope=$6 OR access_scope=$11) AND seq<$7 AND (expires_at IS NULL OR expires_at>clock_timestamp())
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
    .fetch_all(&mut *tx)
    .await?;
    let root = if prompt && !rows.iter().any(|r| r.ts == s.root) {
        sqlx::query_as::<_,Stored>("SELECT seq,run_id,ts,sealed,access_scope FROM thread_turns
            WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
            AND ts=root AND (access_scope=$6 OR access_scope=$8) AND seq<$7 AND (expires_at IS NULL OR expires_at>clock_timestamp())")
            .bind(&s.team_id).bind(s.generation).bind(&s.channel).bind(&s.root).bind(s.scope_revision)
            .bind(&s.access_scope).bind(end).bind(&private).fetch_optional(&mut *tx).await?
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
        let aad = s.aad(
            app,
            (
                "checkpoint",
                state.history_version,
                v,
                through,
                state.checkpoint_until,
            ),
        )?;
        match open(app, &aad, &bytes) {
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
            "SELECT r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.access_scope,
                r.reply_seq,r.actor,r.ts,r.reply_ts,r.text,r.answer,r.recalled,r.expires_at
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
        crate::recall::visible(app, job).await.unwrap_or_default()
    } else {
        vec![]
    };
    // Carry every restriction into this run, so a derivative response
    // cannot be replayed to a teammate or delivered after note revocation.
    let inherit = |pins: Vec<(Uuid, i64)>| {
        if !pins
            .iter()
            .all(|pin| visible.iter().any(|f| (f.id, f.current.revision) == *pin))
        {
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
        let aad = scope.aad(app, ("turn", row.run_id, row.seq, row.ts))?;
        let bytes = open(app, &aad, &row.sealed)?;
        if scope.access_scope == s.access_scope {
            return Ok(Some(serde_json::from_slice(&bytes)?));
        }
        let (turn, pins): (Turn, Vec<(Uuid, i64)>) = serde_json::from_slice(&bytes)?;
        if turn.actor != job.actor || pins.is_empty() || !inherit(pins) {
            return Ok(None);
        }
        Ok(Some(turn))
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
        && inherit(row.recalled)
    {
        turns.push((
            row.reply_seq,
            Turn {
                ts: row.ts,
                reply_ts: row.reply_ts,
                actor: row.actor,
                question: row.text,
                answer: row.answer,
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
    erase(&mut tx, &state.scope).await?;
    tx.commit().await?;
    Ok(())
}

async fn erase(db: &mut PgConnection, s: &Scope) -> Result<()> {
    for stmt in ["UPDATE queue_threads SET forgotten_through=seq,history_version=gen_random_uuid(),
        checkpoint=NULL,checkpoint_seq=NULL,checkpoint_scope=NULL,checkpoint_format=NULL,checkpoint_until=NULL,
        summary_run=NULL,project_version=gen_random_uuid(),project_data=NULL,project_state=NULL,
        project_scope=NULL,project_until=NULL,project_started=NULL,active_until='-infinity'
        WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5",
        "DELETE FROM mcp_context c USING queue_runs r WHERE c.run_id=r.id AND r.team_id=$1 AND r.generation=$2 AND r.channel=$3 AND r.root=$4 AND r.scope_revision=$5",
        "DELETE FROM thread_turns WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5"]{
        sqlx::query(stmt).bind(&s.team_id).bind(s.generation).bind(&s.channel).bind(&s.root).bind(s.scope_revision)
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

/// Read the root and recent turns before this request, independently of the
/// interactive window and checkpoints. Only use evidence valid through the lease.
pub(crate) async fn learning(
    app: &App,
    id: Uuid,
    token: Uuid,
    key: &[u8],
) -> Result<(Job, Vec<(DateTime<Utc>, Turn)>, Option<DateTime<Utc>>)> {
    #[derive(FromRow)]
    struct Snapshot {
        #[sqlx(flatten)]
        job: Job,
        #[sqlx(flatten)]
        scope: Scope,
        cutoff: i64,
        since: DateTime<Utc>,
        forgotten: bool,
    }
    let state:Snapshot=sqlx::query_as(authorized!(
        "SELECT r.*,r.expires_at AS deadline,
          greatest(n.purged_at,clock_timestamp()-interval '24 hours') AS since,
          t.forgotten_through>0 AS forgotten
         FROM authorized_thread_runs r JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
         LEFT JOIN note_scopes n ON n.scope=$3
         WHERE (n.purged_at IS NULL OR n.purged_at<r.received_at) AND r.id=$1 AND r.token=$2 AND r.stage='sent' AND r.admitted AND r.handoff_evidence
         AND r.cutoff>t.forgotten_through AND NOT t.muted AND r.lease_until>clock_timestamp()
         AND r.edit_of IS NULL AND r.proposal IS NULL AND r.watch_parent IS NULL"))
        .bind(id).bind(token).bind(key).fetch_one(&app.db).await?;
    let s = &state.scope;
    let rows = sqlx::query_as::<_, (DateTime<Utc>, i64, Uuid, String, Vec<u8>)>(
        "SELECT received_at,seq,run_id,ts,sealed FROM thread_turns
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
           AND access_scope=$6 AND seq<$7 AND NOT legacy AND received_at>$8
           AND EXISTS(SELECT FROM queue_runs prior WHERE prior.id=thread_turns.run_id
             AND prior.handoff_evidence AND prior.recalled='[]')
           AND (expires_at IS NULL OR expires_at>clock_timestamp()+interval '30 seconds')
         ORDER BY (ts=$4) DESC,seq DESC LIMIT 128",
    )
    .bind(&s.team_id)
    .bind(s.generation)
    .bind(&s.channel)
    .bind(&s.root)
    .bind(s.scope_revision)
    .bind(&s.access_scope)
    .bind(state.cutoff)
    .bind(state.since)
    .fetch_all(&app.db)
    .await?;
    let mut turns = Vec::new();
    for (at, seq, run, ts, sealed) in rows {
        let aad = s.aad(app, ("turn", run, seq, &ts))?;
        turns.push((at, serde_json::from_slice(&open(app, &aad, &sealed)?)?));
    }
    Ok((state.job, turns, (!state.forgotten).then_some(state.since)))
}
