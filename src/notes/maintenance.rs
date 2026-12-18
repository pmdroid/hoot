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
    direct: Option<Uuid>,
    pub(crate) fact: Option<String>,
    pub(crate) origin: Option<FactOrigin>,
    consolidation: Option<Uuid>,
}

/// The worker supplies distilled facts only. Never pass a conversation,
/// provider response, credential or unfiltered model output. The shared
/// validator rejects secrets such as xoxb- or github_pat_ values.
pub(crate) struct Draft {
    pub title: String,
    pub markdown: String,
    pub link: Option<links::Link>,
    pub expected: Option<(Uuid, i64)>,
    pub expires_at: DateTime<Utc>,
}

impl Draft {
    pub(super) fn valid(&self) -> bool {
        self.valid_with(Quotas::default())
    }

    pub(super) fn valid_with(&self, quotas: Quotas) -> bool {
        !self.title.trim().is_empty()
            && self.title.len() <= quotas.title_bytes
            && self
                .title
                .chars()
                .all(|c| c.is_alphanumeric() || " .,-_()/".contains(c))
            && !self.markdown.trim().is_empty()
            && crate::worker::validate_note(&self.title, quotas.title_bytes).is_ok()
            && crate::worker::validate_note(&self.markdown, quotas.document_bytes).is_ok()
    }
}

pub(super) async fn lock(db: &mut PgConnection, key: &[u8]) -> Result<()> {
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

async fn check_installations(
    db: &mut PgConnection,
    audience: &Audience<'_>,
    source: &Source,
) -> Result<()> {
    // Pins are immutable for the lifetime of the run. Only installations
    // can change epoch/state, and the runtime role cannot UPDATE pins.
    let enabled: Vec<String> = sqlx::query_scalar(
        "SELECT p.plugin_id FROM plugin_pins p JOIN plugin_installations i USING(team_id,plugin_id,epoch)
         WHERE p.run_id=$1 AND p.team_id=$2 AND i.state='enabled' FOR SHARE OF i",
    ).bind(source.run).bind(&source.team_id).fetch_all(db).await?;
    if !audience
        .pinned
        .ok_or(Error::Denied)?
        .iter()
        .all(|g| enabled.contains(&g.plugin))
    {
        return Err(Error::Denied);
    }
    Ok(())
}

async fn reserve(
    db: &mut PgConnection,
    app: &App,
    key: &[u8],
    operation: &[u8],
    source: &Source,
    path: &str,
) -> Result<()> {
    let deadline = source
        .expires_at
        .min(source.verified_at + Duration::hours(24));
    let restrictions = crypto::tag(&app.config, ("restrictions", source))?;
    let path_key = crypto::path_key(&app.config, key, path)?;
    let inserted = sqlx::query(
            "INSERT INTO note_operations(scope,operation,expires_at,restrictions)
            SELECT scope,$2,$3,$5 FROM note_scopes WHERE scope=$1 AND purged_at<$4 AND $3>clock_timestamp()
              AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=$1 AND d.path_key=$6 AND d.forgotten_at>$4)
            ON CONFLICT(scope,operation) DO UPDATE SET consumed=false
            WHERE NOT note_operations.consumed AND note_operations.restrictions=excluded.restrictions",
        )
            .bind(key).bind(operation).bind(deadline).bind(source.verified_at).bind(restrictions)
            .bind(path_key).execute(db).await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// True when a pre-forget source turn must not recreate this topic.
pub(super) async fn forgotten_since(
    db: &mut PgConnection,
    path_key: &[u8],
    key: &[u8],
    verified_at: DateTime<Utc>,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM note_deletions
         WHERE scope=$1 AND path_key=$2 AND forgotten_at>$3)",
    )
    .bind(key)
    .bind(path_key)
    .bind(verified_at)
    .fetch_one(&mut *db)
    .await?)
}

/// Atomically hide one file, invalidate its index cache, and leave a
/// content-free provenance marker that fences pre-forget work. Ciphertext is
/// removed by the retryable cleanup pass.
pub(super) async fn mark_forgotten(
    app: &App,
    db: &mut PgConnection,
    key: &[u8],
    file: &File,
    operation: Option<Vec<u8>>,
) -> Result<()> {
    let now = clock(&mut *db).await?;
    let path_key = crypto::path_key(&app.config, key, &file.path)?;
    let hidden = sqlx::query("UPDATE note_files SET path_key=NULL WHERE scope=$1 AND id=$2")
        .bind(key)
        .bind(file.id)
        .execute(&mut *db)
        .await?;
    if hidden.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    sqlx::query(
        "INSERT INTO note_deletions(scope,file_id,deleted_at,operation,forgotten_at,path_key)
         VALUES ($1,$2,$3,$4,$3,$5)
         ON CONFLICT(scope,file_id) DO UPDATE SET deleted_at=excluded.deleted_at,
             operation=excluded.operation,forgotten_at=excluded.forgotten_at,path_key=excluded.path_key",
    )
    .bind(key)
    .bind(file.id)
    .bind(now)
    .bind(operation)
    .bind(path_key)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE note_operations SET request=NULL WHERE scope=$1 AND file_id=$2 AND octet_length(request)>32")
        .bind(key).bind(file.id).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE note_scopes SET index_generation=index_generation+1,index_sealed=NULL
         WHERE scope=$1",
    )
    .bind(key)
    .execute(&mut *db)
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
        audience.workspace_publisher(app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        if !audience.source_live(&source, now)
            || !audience.permits(app, &w, std::slice::from_ref(&source), now)
        {
            return Err(Error::Denied);
        }
        reserve(&mut tx, app, &key, &operation, &source, path).await?;
        tx.commit().await?;
        Ok(Ticket {
            key,
            operation,
            path: path.into(),
            source,
            lease: None,
            direct: None,
            fact: None,
            origin: None,
            consolidation: None,
        })
    }

    pub(crate) async fn reserve_call(
        &self,
        app: &App,
        audience: &Audience<'_>,
        source: &Source,
        token: Uuid,
        root: &str,
        text: &str,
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
        check_installations(&mut tx, audience, source).await?;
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
              AND admitted AND received_at=$4 AND channel=$5 AND scope_revision=$6
              AND team_id=$7 AND generation=$8 AND actor=$9 AND root=$10 AND text=$11
              AND grants=$12 AND ts::numeric*1000000=$13::bigint
              AND received_at + interval '24 hours' > clock_timestamp()
              AND EXISTS (SELECT FROM queue_threads t WHERE
                  (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=
                  (queue_runs.team_id,queue_runs.generation,queue_runs.channel,queue_runs.root,queue_runs.scope_revision)
                  AND NOT t.muted AND queue_runs.cutoff>t.forgotten_through FOR UPDATE)
              AND EXISTS (SELECT 1 FROM note_scopes WHERE scope=$3 AND purged_at<$4)",
        )
        .bind(source.run)
        .bind(token)
        .bind(&key)
        .bind(source.verified_at)
        .bind(&w.channel)
        .bind(w.scope_revision)
        .bind(&source.team_id)
        .bind(source.generation)
        .bind(audience.actor)
        .bind(root)
        .bind(text)
        .bind(sqlx::types::Json(audience.pinned))
        .bind(source.event_micros)
        .execute(&mut *tx)
        .await?;
        if reserved.rows_affected() != 1 {
            return Err(Error::Denied);
        }
        tx.commit().await?;

        Ok(())
    }

    pub(crate) async fn start_direct(
        &self,
        app: &App,
        ticket: &Ticket,
        files: &[File],
        original: &str,
    ) -> Result<Option<(Uuid, i64, String, String)>> {
        let Ticket {
            key,
            operation,
            source,
            ..
        } = ticket;
        let mut tx = app.db.begin().await?;
        lock(&mut tx, key).await?;
        type DirectRow = (Option<Uuid>, Option<i64>, Option<Vec<u8>>);
        let previous: Option<DirectRow> = sqlx::query_as(
            "SELECT file_id,revision,request FROM note_operations WHERE scope=$1 AND operation=$2
             AND expires_at>clock_timestamp() AND restrictions=$3",
        )
        .bind(key)
        .bind(operation)
        .bind(crypto::tag(&app.config, ("restrictions", source))?)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(previous) = previous {
            let (Some(id), Some(revision), Some(sealed)) = previous else {
                return Err(Error::Conflict);
            };
            let file = files
                .iter()
                .find(|f| f.id == id && f.current.revision == revision)
                .ok_or(Error::Conflict)?;
            let aad = crypto::tag(&app.config, ("direct receipt", key, operation, id))?;
            let bytes = crypto::open_index(&app.config, &aad, revision, &sealed)?;
            let (message, fact): (String, String) =
                serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
            if message != original || !file.current.markdown.contains(&fact) {
                return Err(Error::Conflict);
            }
            return Ok(Some((id, revision, fact, file.path.clone())));
        }
        reserve(&mut tx, app, key, operation, source, &ticket.path).await?;
        tx.commit().await?;
        Ok(None)
    }

    pub(crate) async fn admit_direct(
        &self,
        app: &App,
        audience: &Audience<'_>,
        path: &str,
        source: Source,
        token: Uuid,
    ) -> Result<Ticket> {
        if !valid_path(path) {
            return Err(Error::Invalid);
        }
        let key = audience.scope.key(&app.config)?;
        let operation = crypto::tag(&app.config, ("direct", &key, source.run))?;
        Ok(Ticket {
            key,
            operation,
            path: path.into(),
            source,
            lease: None,
            direct: Some(token),
            fact: None,
            origin: None,
            consolidation: None,
        })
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

    #[rustfmt::skip]
    pub(crate) async fn admit_consolidation(&self, app: &App, audience: &Audience<'_>, path: &str, source: Source, token: Uuid) -> Result<Ticket> {
        if !valid_path(path) { return Err(Error::Invalid); }
        audience.verify(app).await?;
        let key = audience.scope.key(&app.config)?;
        let operation = crypto::tag(&app.config, ("consolidation", &key, token, path))?;
        let mut tx = app.db.begin().await?;
        lock(&mut tx, &key).await?;
        let w = audience.live(app, &mut tx).await?;
        audience.workspace_publisher(app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        if !audience.source_live(&source, now) || !audience.permits(app, &w, std::slice::from_ref(&source), now) { return Err(Error::Denied); }
        reserve(&mut tx, app, &key, &operation, &source, path).await?;
        tx.commit().await?;
        Ok(Ticket { key, operation, path: path.into(), source, lease: None, direct: None, fact:None, origin:None, consolidation: Some(token) })
    }

    pub(crate) async fn publish(
        &self,
        app: &App,
        audience: &Audience<'_>,
        ticket: &Ticket,
        draft: Draft,
    ) -> Result<(Uuid, i64)> {
        self.publish_batch(app, audience, "", vec![(ticket, draft)])
            .await
    }

    // The scope lock and final lease check cover every file. Any failed
    // revision check rolls back all receipts and sealed rows together.
#[rustfmt::skip]
    pub(crate) async fn publish_batch(
        &self,
        app: &App,
        audience: &Audience<'_>,
        original: &str,
        changes: Vec<(&Ticket, Draft)>,
    ) -> Result<(Uuid, i64)> {
        self.publish_batch_with(app, audience, original, changes, PublishOptions::default()).await
    }

    #[rustfmt::skip]
    pub(crate) async fn publish_batch_with(
        &self,
        app: &App,
        audience: &Audience<'_>,
        original: &str,
        changes: Vec<(&Ticket, Draft)>,
        options: PublishOptions,
    ) -> Result<(Uuid, i64)> {
        let ticket = changes.first().ok_or(Error::Invalid)?.0;
        if changes
            .iter()
            .any(|(item, draft)| !valid_path(&item.path) || !draft.valid_with(app.config.notes))
        {
            return Err(Error::Invalid);
        }
        audience.verify(app).await?;
        let key = audience.scope.key(&app.config)?;
        let mut tx = app.db.begin().await?;
        lock(&mut tx, &key).await?;
        let w = audience.live(app, &mut tx).await?;
        audience.workspace_publisher(app, &mut tx).await?;
        if let Some(token) = options.lease {
            let held = sqlx::query_scalar::<_, i32>("SELECT 1 FROM note_scopes WHERE scope=$1 AND consolidation_owner=$2 AND consolidation_until>clock_timestamp() FOR UPDATE")
                .bind(&key).bind(token).fetch_optional(&mut *tx).await?;
            if held.is_none() { return Err(Error::Denied); }
        }
        if !options.expected.is_empty() {
            let files = load(app, &mut tx, &key).await?;
            for (id, revision) in &options.expected {
                if !files.iter().any(|f| f.id==*id && f.current.revision==*revision) { return Err(Error::Conflict); }
            }
        }
        let mut result = None;
        for (item, draft) in changes {
            let expected_operation = if item.direct.is_some() {
                crypto::tag(&app.config, ("direct", &key, item.source.run))?
            } else if let Some(token) = item.consolidation {
                crypto::tag(&app.config, ("consolidation", &key, token, &item.path))?
            } else { crypto::tag(&app.config, ("operation", &key, item.source.run, &item.path))? };
            if item.source != ticket.source
                || item.lease != ticket.lease
                || item.consolidation != ticket.consolidation
                || key != item.key
                || item.operation != expected_operation
            {
                return Err(Error::Denied);
            }
            if item.direct.is_some() {
                reserve(
                    &mut tx,
                    app,
                    &key,
                    &item.operation,
                    &item.source,
                    &item.path,
                )
                .await?;
            }
            result = Some(write(app, audience, &mut tx, &w, item, draft, &options.carry).await?);
        }
        if let Some((id, revision)) = result && !options.contributors.is_empty() {
            let sealed = crypto::seal_contributors(&app.config, &key, id, revision, &options.contributors)?;
            let updated = sqlx::query("UPDATE note_files SET contributors=$4 WHERE scope=$1 AND id=$2 AND revision=$3")
                .bind(&key).bind(id).bind(revision).bind(sealed).execute(&mut *tx).await?;
            if updated.rows_affected()!=1 { return Err(Error::Conflict); }
        }
        for (id, revision) in options.archive {
            let archived = sqlx::query("UPDATE note_files SET path_key=NULL WHERE scope=$1 AND id=$2 AND revision=$3
                AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=note_files.scope AND d.file_id=note_files.id)")
                .bind(&key).bind(id).bind(revision).execute(&mut *tx).await?;
            if archived.rows_affected()!=1 { return Err(Error::Conflict); }
            sqlx::query("INSERT INTO note_deletions(scope,file_id,deleted_at) VALUES ($1,$2,clock_timestamp())")
                .bind(&key).bind(id).execute(&mut *tx).await?;
        }
        if let Some(token) = ticket.direct {
            check_installations(&mut tx, audience, &ticket.source).await?;
            let owned=sqlx::query_as::<_,(String,DateTime<Utc>)>("SELECT r.text,r.expires_at FROM queue_runs r JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
                WHERE r.id=$1 AND r.token=$2 AND r.actor=$3 AND r.stage='read' AND r.admitted
                AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
                AND r.cutoff>t.forgotten_through AND NOT t.muted FOR UPDATE OF r,t")
                .bind(ticket.source.run).bind(token).bind(audience.actor).fetch_optional(&mut *tx).await?;
            let (message,expiry) = owned.ok_or(Error::Denied)?;
            let (id, revision) = result.ok_or(Error::Invalid)?;
            let aad = crypto::tag(&app.config, ("direct receipt", &key, &ticket.operation, id))?;
            if message!=original {return Err(Error::Denied);}
            let bytes = serde_json::to_vec(&(message,ticket.fact.as_ref().ok_or(Error::Invalid)?)).map_err(|_| Error::Storage)?;
            let sealed = crypto::seal_index(&app.config,&aad,revision,&bytes)?;
            sqlx::query("UPDATE note_operations SET request=$3,file_id=$4,revision=$5,expires_at=least(expires_at,$6)
                WHERE scope=$1 AND operation=$2 AND consumed")
                .bind(&key).bind(&ticket.operation).bind(sealed).bind(id).bind(revision).bind(expiry).execute(&mut *tx).await?;
        }
        if let Some(token) = ticket.lease {
            check_installations(&mut tx, audience, &ticket.source).await?;
            let owned = sqlx::query(
                "UPDATE queue_runs SET token=NULL, lease_until=NULL
                WHERE id=$1 AND token=$2 AND stage='sent' AND NOT learn_pending AND admitted
                  AND team_id=$3 AND generation=$4 AND channel=$5 AND scope_revision=$6
                  AND actor=$7 AND grants=$8 AND received_at=$9 AND ts::numeric*1000000=$10::bigint AND text=$11
                  AND EXISTS (SELECT FROM queue_threads t WHERE
                  (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=
                  (queue_runs.team_id,queue_runs.generation,queue_runs.channel,queue_runs.root,queue_runs.scope_revision)
                  AND NOT t.muted AND queue_runs.cutoff>t.forgotten_through FOR UPDATE)
              AND lease_until>clock_timestamp() AND expires_at>clock_timestamp()",
            )
            .bind(ticket.source.run)
            .bind(token)
            .bind(&w.team_id)
            .bind(w.generation)
            .bind(&w.channel)
            .bind(w.scope_revision)
            .bind(audience.actor)
            .bind(sqlx::types::Json(audience.pinned))
            .bind(ticket.source.verified_at)
            .bind(ticket.source.event_micros)
            .bind(original)
            .execute(&mut *tx)
            .await?;
            if owned.rows_affected() != 1 {
                return Err(Error::Denied);
            }
        }
        if let Some(token) = options.lease {
            let settled = sqlx::query("UPDATE note_scopes SET consolidation_owner=NULL, consolidation_until='-infinity',
                consolidated_generation=index_generation, consolidated_at=clock_timestamp()
                WHERE scope=$1 AND consolidation_owner=$2 AND consolidation_until>clock_timestamp()")
                .bind(&key).bind(token).execute(&mut *tx).await?;
            if settled.rows_affected()!=1 { return Err(Error::Denied); }
        }
        tx.commit().await?;
        result.ok_or(Error::Invalid)
    }
}

#[rustfmt::skip]
#[derive(Default)]
pub(crate) struct PublishOptions {
    pub carry: Vec<Source>, pub expected: Vec<(Uuid, i64)>, pub archive: Vec<(Uuid, i64)>,
    pub contributors: Vec<(Uuid, i64)>, pub lease: Option<Uuid>,
}

#[rustfmt::skip]
async fn write(
    app: &App,
    audience: &Audience<'_>,
    db: &mut PgConnection,
    w: &Workspace,
    ticket: &Ticket,
    draft: Draft,
    carry: &[Source],
) -> Result<(Uuid, i64)> {
    let key = &ticket.key;
    let consumed = sqlx::query(
            "UPDATE note_operations SET consumed=true
            WHERE scope=$1 AND operation=$2 AND NOT consumed AND expires_at>clock_timestamp() AND restrictions=$3",
        )
            .bind(key).bind(&ticket.operation).bind(crypto::tag(&app.config, ("restrictions",&ticket.source))?).execute(&mut *db).await?;
    if consumed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    let files = load(app, &mut *db, key).await?;
    let full = files.len() >= app.config.notes.files;
    let old = files.into_iter().find(|f| f.path == ticket.path);

    let now = clock(&mut *db).await?;
    if !audience.source_live(&ticket.source, now) {
        return Err(Error::Denied);
    }
    if old
        .as_ref()
        .is_some_and(|f| !audience.permits(app, w, &f.current.sources, now))
    {
        return Err(Error::Denied);
    }
    if old.as_ref().map(|f| (f.id, f.current.revision)) != draft.expected
        || (old.is_none() && full)
    {
        return Err(Error::Conflict);
    }
    if ticket.direct.is_some() && let Some(file)=&old {
        if file.current.sources.iter().any(|s| s.actor!=ticket.source.actor) || file.current.link!=draft.link {
            return Err(Error::Conflict);
        }
        if file.current.markdown==draft.markdown {return Ok((file.id,file.current.revision));}
    }
    let mut sources = vec![ticket.source.clone()];
    for source in carry { if !sources.contains(source) { sources.push(source.clone()); } }

    let mut expires_at = draft.expires_at;
    if let Some(f) = &old {
        // Carry every restriction forward even when its revision ages out.
        for s in &f.current.sources {
            if !sources.contains(s) {
                sources.push(s.clone())
            }
        }
        // Preserve legacy recorded deadlines on ordinary updates.
        expires_at = expires_at.min(f.current.expires_at);
    }
    if sources.len() > app.config.notes.sources
        || expires_at <= now
        || !audience.permits(app, w, &sources, now)
    {
        return Err(Error::Denied);
    }
    store(
        app,
        db,
        key,
        &ticket.path,
        old,
        Version { origins: ticket.origin.iter().cloned().collect(),
            revision: 1,
            title: draft.title,
            markdown: draft.markdown,
            link: draft.link,
            sources,
            updated_at: now,
            expires_at,
        },
    )
    .await
}

async fn revision_row(
    app: &App,
    db: &mut PgConnection,
    key: &[u8],
    file_id: Uuid,
    path_key: &[u8],
    version: &Version,
    ignore_conflict: bool,
) -> Result<bool> {
    let row = crypto::RevisionRow::seal(&app.config, key, file_id, path_key.to_vec(), version)?;
    let source = version.sources.first();
    let actor = match source.and_then(|s| s.actor.as_deref()) {
        Some(actor) => Some(crypto::actor_key(&app.config, key, actor)?),
        None => None,
    };
    let sql = if ignore_conflict {
        "INSERT INTO note_revisions(scope,file_id,revision,path_key,source_run,actor,
             generation,updated_at,expires_at,sealed)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
         ON CONFLICT(scope,file_id,revision) DO NOTHING"
    } else {
        "INSERT INTO note_revisions(scope,file_id,revision,path_key,source_run,actor,
             generation,updated_at,expires_at,sealed)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"
    };
    let result = sqlx::query(sql)
        .bind(key)
        .bind(file_id)
        .bind(row.revision)
        .bind(&row.path_key)
        .bind(source.map(|s| s.run))
        .bind(actor)
        .bind(source.map_or(app.config.generation, |s| s.generation))
        .bind(version.updated_at)
        .bind(row.expires_at)
        .bind(&row.sealed)
        .execute(&mut *db)
        .await;
    match result {
        Ok(written) => Ok(written.rows_affected() == 1),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23505") => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) async fn backfill_revisions(
    app: &App,
    db: &mut PgConnection,
    key: &[u8],
    file: &File,
    path_key: &[u8],
) -> Result<()> {
    for version in std::iter::once(&file.current).chain(file.history.iter()) {
        revision_row(app, db, key, file.id, path_key, version, true).await?;
    }
    Ok(())
}

pub(super) async fn store(
    app: &App,
    db: &mut PgConnection,
    key: &[u8],
    path: &str,
    old: Option<File>,
    mut current: Version,
) -> Result<(Uuid, i64)> {
    if !valid_path(path) {
        return Err(Error::Invalid);
    }
    let path_key = crypto::path_key(&app.config, key, path)?;
    if let Some(source) = current.sources.first()
        && forgotten_since(&mut *db, &path_key, key, source.verified_at).await?
    {
        return Err(Error::Conflict);
    }
    let mut history = Vec::new();
    let (id, learned_at) = if let Some(f) = old {
        if let (Some(new), Some(last)) = (
            current.sources[0].event_micros,
            f.current.sources[0].event_micros,
        ) && last >= new
            && (path.starts_with("channel/") || path.starts_with("personal/"))
        {
            return Err(Error::Conflict);
        }
        if f.history.len() + 2 > app.config.notes.revisions {
            return Err(Error::Conflict);
        }
        let old_key = crypto::path_key(&app.config, key, &f.path)?;
        backfill_revisions(app, db, key, &f, &old_key).await?;
        // Direct edits append or replace in place. Carry forward only
        // unchanged lines, never the author of a superseded fact.
        for origin in &f.current.origins {
            if !current.origins.iter().any(|o| o.line == origin.line)
                && let Some(index) = origin.line.checked_sub(1)
                && let Some(line) = f.current.markdown.lines().nth(index)
                && current.markdown.lines().nth(index) == Some(line)
            {
                current.origins.push(origin.clone());
            }
        }
        current.origins.sort_by_key(|o| o.line);
        current.revision = f.current.revision + 1;
        history.push(f.current);
        history.extend(f.history);
        (f.id, f.learned_at)
    } else {
        (Uuid::new_v4(), current.updated_at)
    };
    let revision = current.revision;
    let expires_at = current.expires_at;
    let duplicate: Option<Uuid> = sqlx::query_scalar(
        "SELECT f.id FROM note_files f WHERE f.scope=$1 AND f.path_key=$2 AND f.id<>$3
           AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id)
         LIMIT 1",
    )
    .bind(key)
    .bind(&path_key)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?;
    if duplicate.is_some() {
        return Err(Error::Conflict);
    }
    let sealed = File {
        id,
        path: path.into(),
        learned_at,
        current: current.clone(),
        history: Vec::new(),
    };
    let row = crypto::Row::seal(&app.config, key, &sealed)?;
    let written = sqlx::query(
        "INSERT INTO note_files(scope,id,revision,expires_at,sealed,path_key,durable)
         SELECT $1,$2,$3,$4,$5,$6,$7 WHERE $4>clock_timestamp()
         ON CONFLICT(scope,id) DO UPDATE SET revision=excluded.revision,
             expires_at=excluded.expires_at,sealed=excluded.sealed,path_key=excluded.path_key,contributors=NULL
         WHERE note_files.revision=excluded.revision-1",
    )
    .bind(key)
    .bind(id)
    .bind(revision)
    .bind(expires_at)
    .bind(row.sealed)
    .bind(&path_key)
    .bind(row.durable)
    .execute(&mut *db)
    .await?;
    if written.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    if !revision_row(app, db, key, id, &path_key, &current, false).await? {
        return Err(Error::Conflict);
    }
    Ok((id, revision))
}

pub(crate) async fn rebuild(app: &App, scope: &Scope) -> Result<()> {
    let key = scope.key(&app.config)?;
    let mut tx = app.db.begin().await?;
    lock(&mut tx, &key).await?;
    let rows = sqlx::query_as::<_, crypto::Row>(
        "SELECT f.id, f.revision, f.expires_at, f.sealed, f.durable FROM note_files f
         WHERE f.scope=$1 AND NOT EXISTS
           (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id)",
    )
    .bind(&key)
    .fetch_all(&mut *tx)
    .await?;
    let mut pending = Vec::new();
    let mut seen = std::collections::HashMap::new();
    for row in rows {
        let file = row.open(&app.config, &key)?;
        let path_key = crypto::path_key(&app.config, &key, &file.path)?;
        if seen.insert(path_key.clone(), file.id).is_some() {
            return Err(Error::Conflict);
        }
        pending.push((path_key, file));
    }
    for (path_key, file) in pending {
        let other: Option<Uuid> = sqlx::query_scalar(
            "SELECT f.id FROM note_files f WHERE f.scope=$1 AND f.path_key=$2 AND f.id<>$3
               AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id)
             LIMIT 1",
        )
        .bind(&key)
        .bind(&path_key)
        .bind(file.id)
        .fetch_optional(&mut *tx)
        .await?;
        if other.is_some() {
            return Err(Error::Conflict);
        }
        sqlx::query(
            "UPDATE note_files SET path_key=$3 WHERE scope=$1 AND id=$2
               AND path_key IS DISTINCT FROM $3",
        )
        .bind(&key)
        .bind(file.id)
        .bind(&path_key)
        .execute(&mut *tx)
        .await?;
        backfill_revisions(app, &mut tx, &key, &file, &path_key).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Internal privacy invalidation works even after membership or access is lost.
/// Fence the whole scope, including pending work and previously issued retries.
pub(crate) async fn purge(app: &App, scope: &Scope) -> Result<()> {
    let key = scope.key(&app.config)?;
    let mut tx = app.db.begin().await?;
    lock(&mut tx, &key).await?;
    sqlx::query(
        "UPDATE note_scopes SET purged_at=clock_timestamp(),
            index_generation=index_generation+1,index_sealed=NULL WHERE scope=$1",
    )
    .bind(&key)
    .execute(&mut *tx)
    .await?;
    for sql in [
        "DELETE FROM note_revisions WHERE scope=$1",
        "DELETE FROM note_deletions WHERE scope=$1",
        "DELETE FROM note_files WHERE scope=$1",
        "DELETE FROM note_operations WHERE scope=$1",
    ] {
        sqlx::query(sql).bind(&key).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) fn match_one<'a>(files: &'a [File], folder: &str, target: &str) -> Match<'a> {
    let mut matches = files.iter().filter(|f| {
        f.path.starts_with(folder)
            && (if target == "link" {
                f.current.link.is_some()
            } else {
                f.current
                    .markdown
                    .trim()
                    .trim_end_matches('.')
                    .to_lowercase()
                    == target.trim_end_matches('.')
                    || f.path == target
                    || Uuid::parse_str(target).is_ok_and(|id| id == f.id)
                    || f.current
                        .link
                        .as_ref()
                        .is_some_and(|l| l.url.to_lowercase() == target.trim_matches(['<', '>']))
            })
    });
    let Some(file) = matches.next() else {
        return Match::None;
    };
    if matches.next().is_some() {
        Match::Ambiguous
    } else {
        Match::One(file)
    }
}

pub(super) enum Match<'a> {
    None,
    One(&'a File),
    Ambiguous,
}

pub(super) fn matching<'a>(files: &'a [File], folder: &str, target: &str) -> Option<&'a File> {
    match match_one(files, folder, target) {
        Match::One(file) => Some(file),
        Match::None | Match::Ambiguous => None,
    }
}

#[rustfmt::skip]
async fn contributor_links(app: &App, db: &mut PgConnection, key: &[u8], file: &File, forgotten: &[Uuid]) -> Result<bool> {
    let sealed: Option<Vec<u8>> = sqlx::query_scalar("SELECT contributors FROM note_files
        WHERE scope=$1 AND id=$2 AND revision=$3 AND contributors IS NOT NULL")
        .bind(key).bind(file.id).bind(file.current.revision).fetch_optional(&mut *db).await?;
    let Some(sealed) = sealed else { return Ok(false); };
    let ids = crypto::open_contributors(&app.config, key, file.id, file.current.revision, &sealed)?;
    Ok(ids.iter().any(|(id, _)| forgotten.contains(id)))
}

pub(crate) enum ForgetOutcome {
    Removed,
    NotFound,
    Ambiguous,
}

async fn cleanup_after_forget(app: &App) {
    if let Err(error) = cleanup(&app.db).await {
        tracing::warn!(event = "notes.cleanup", outcome = "retry", ?error);
    }
}

// Use encrypted receipts instead of trying to reverse a paraphrase. Only a
// single-fact current revision may be forgotten by its original wording.
async fn match_original<'a>(
    app: &App,
    db: &mut PgConnection,
    key: &[u8],
    files: &'a [File],
    actor: &str,
    target: &str,
) -> Result<Match<'a>> {
    let mut eligible = std::collections::HashMap::new();
    for f in files {
        let Some(source) = f.current.sources.first() else {
            continue;
        };
        if f.path.starts_with("channel/")
            && !f.current.markdown.contains('\n')
            && source.actor.as_deref() == Some(actor)
        {
            let operation = crypto::tag(&app.config, ("direct", key, source.run))?;
            eligible.insert(operation, f);
        }
    }
    if eligible.is_empty() {
        return Ok(Match::None);
    }
    let receipts=sqlx::query_as::<_,(Vec<u8>,Uuid,i64,Vec<u8>)>("SELECT operation,file_id,revision,request FROM note_operations
        WHERE scope=$1 AND operation=ANY($2) AND consumed AND file_id IS NOT NULL AND revision IS NOT NULL
        AND expires_at>clock_timestamp() AND octet_length(request)>32")
        .bind(key).bind(eligible.keys().cloned().collect::<Vec<_>>()).fetch_all(db).await?;
    let mut matched = Match::None;
    for (operation, id, revision, sealed) in receipts {
        let Some(&file) = eligible.get(&operation) else {
            continue;
        };
        if file.id != id || file.current.revision != revision {
            continue;
        }
        let aad = crypto::tag(&app.config, ("direct receipt", key, &operation, id))?;
        let bytes = crypto::open_index(&app.config, &aad, revision, &sealed)?;
        let (message, fact): (String, String) =
            serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
        if fact == file.current.markdown && crate::worker::original_matches(&message, target) {
            if !matches!(matched, Match::None) {
                return Ok(Match::Ambiguous);
            }
            matched = Match::One(file);
        }
    }
    Ok(matched)
}

#[rustfmt::skip]
pub(crate) async fn forget_channel(
    app: &App,
    j: &crate::Job,
    target: &str,
) -> Result<ForgetOutcome> {
    let scope = Scope::Channel {
        channel: j.channel.clone(),
        revision: j.scope_revision,
    };
    let audience = Audience {
        scope: &scope,
        actor: &j.actor,
        pinned: Some(j.pinned_grants()),
    };
    audience.verify(app).await?;
    let key = scope.key(&app.config)?;
    let mut tx = app.db.begin().await?;
    lock(&mut tx, &key).await?;
    let w = audience.live(app, &mut tx).await?;
    let files = load(app, &mut tx, &key).await?;
    let now = clock(&mut tx).await?;
    // A logical section may still carry an old internal path, but that path
    // must never determine who can see, match, or forget it.
    let visible: Vec<_> = files.iter().filter(|file| {
        !file.path.starts_with("personal/")
            && file.current.expires_at > now
            && audience.permits(app, &w, &file.current.sources, now)
    }).cloned().collect();
    let mut matched = match_one(&visible, "", target);
    if matches!(matched, Match::None) {
        matched=match_original(app,&mut tx,&key,&visible,&j.actor,target).await?;
    }
    let file = match matched {
        Match::None => return Ok(ForgetOutcome::NotFound),
        Match::Ambiguous => return Ok(ForgetOutcome::Ambiguous),
        Match::One(file) => file,
    };
    if !audience.permits(app, &w, &file.current.sources, clock(&mut tx).await?) {
        return Err(Error::Denied);
    }
    if file.current.sources[0].actor.as_deref() != Some(&j.actor) {
        let admin = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM dashboard_owner WHERE team_id=$1 AND actor=$2 FOR SHARE)
             OR EXISTS(SELECT 1 FROM dashboard_admin WHERE team_id=$1 AND actor=$2 FOR SHARE)",
        )
        .bind(&j.team_id)
        .bind(&j.actor)
        .fetch_one(&mut *tx)
        .await?;
        if !admin {
            return Ok(ForgetOutcome::NotFound);
        }
    }
    let owned = sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM queue_runs r JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
         WHERE r.id=$1 AND r.token=$2 AND r.actor=$3 AND r.text=$4 AND r.stage='read' AND r.admitted
           AND r.channel=$5 AND r.team_id=$6 AND r.generation=$7 AND r.scope_revision=$8
           AND r.watch_parent IS NULL AND r.edit_of IS NULL AND r.lease_until>clock_timestamp()
           AND r.expires_at>clock_timestamp() AND r.cutoff>t.forgotten_through AND NOT t.muted
         FOR UPDATE OF r,t",
    )
    .bind(j.id)
    .bind(j.token)
    .bind(&j.actor)
    .bind(&j.text)
    .bind(&j.channel)
    .bind(&j.team_id)
    .bind(j.generation)
    .bind(j.scope_revision)
    .fetch_optional(&mut *tx)
    .await?;
    if owned.is_none() {
        return Ok(ForgetOutcome::NotFound);
    }
    let mut forgotten = vec![file.id];
    loop {
        let mut grew = false;
        for candidate in &files {
            if !forgotten.contains(&candidate.id) && contributor_links(app, &mut tx, &key, candidate, &forgotten).await? {
                forgotten.push(candidate.id); grew = true;
            }
        }
        if !grew { break; }
    }
    for target in files.iter().filter(|f| forgotten.contains(&f.id)) {
        let operation = if target.id == file.id { Some(crypto::tag(&app.config, ("forget", &key, j.id, file.id))?) } else { None };
        mark_forgotten(app, &mut tx, &key, target, operation).await?;
    }
    tx.commit().await?;
    cleanup_after_forget(app).await;
    Ok(ForgetOutcome::Removed)
}

#[cfg(test)]
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn installation_lock_with_documented_pin_grants(db: PgPool) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    let role = format!("notes_test_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(&format!(
        "CREATE ROLE {role} NOLOGIN;
        GRANT USAGE ON SCHEMA public TO {role};
        GRANT SELECT, INSERT ON plugin_pins TO {role};
        GRANT SELECT, INSERT, UPDATE ON plugin_installations TO {role};
        GRANT SELECT, INSERT, UPDATE, DELETE ON note_scopes, note_files,
            note_operations, note_revisions, note_deletions TO {role};
        SET LOCAL ROLE {role}"
    ))
    .execute(&mut *tx)
    .await?;
    let scope = Scope::Channel {
        channel: "C1".into(),
        revision: 1,
    };
    let audience = Audience {
        scope: &scope,
        actor: "U1",
        pinned: Some(&[]),
    };
    let source = Source {
        scope: scope.clone(),
        actor: Some("U1".into()),
        run: Uuid::new_v4(),
        grants: vec![],
        team_id: "T1".into(),
        app_id: "A1".into(),
        generation: 1,
        event_micros: None,
        verified_at: Utc::now(),
        expires_at: Utc::now() + Duration::days(1),
    };
    check_installations(&mut tx, &audience, &source)
        .await
        .unwrap();
    // The documented runtime grants also cover the publication lock and the
    // complete encrypted note commit, including immutable insert-only pins.
    let app = crate::fixtures::offline_app();
    let key = scope.key(&app.config).unwrap();
    lock(&mut tx, &key).await.unwrap();
    let now = Utc::now();
    store(
        &app,
        &mut tx,
        &key,
        "services/granted.md",
        None,
        Version {
            origins: vec![],
            revision: 1,
            title: "Granted".into(),
            markdown: "Published with documented app grants.".into(),
            link: None,
            sources: vec![source],
            updated_at: now,
            expires_at: now + Duration::days(1),
        },
    )
    .await
    .unwrap();
    let committed: i64 = sqlx::query_scalar("SELECT count(*) FROM note_files")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(committed, 1);
    tx.rollback().await
}
