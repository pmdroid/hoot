//! Scoped store over encrypted notes. Paths, bodies and audiences never appear
//! in SQL parameters except as keyed lookups or authenticated envelopes.
use super::maintenance::{Draft, backfill_revisions, lock, store};
use super::*;
#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Receipt { pub id: Uuid, pub revision: i64, pub operation: Vec<u8> }
#[rustfmt::skip]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Page<T> { pub items: Vec<T>, pub next: Option<String> }
#[rustfmt::skip]
pub(crate) struct Store<'a> { app: &'a App, audience: &'a Audience<'a>, source: Source }
type StoredOp = (Option<Vec<u8>>, bool, Option<Uuid>, Option<i64>);
#[rustfmt::skip]
struct Mutation<'a> {
    scope: Vec<u8>, op: Vec<u8>, tx: sqlx::Transaction<'a, sqlx::Postgres>, w: Workspace, now: DateTime<Utc>,
}
#[rustfmt::skip]
impl<'a> Store<'a> {
    pub(crate) fn new(app: &'a App, audience: &'a Audience<'a>, source: Source) -> Self {
        Self { app, audience, source }
    }
    async fn claim(&self, db: &mut PgConnection, scope: &[u8], op: &[u8], request: &[u8]) -> Result<Option<Receipt>> {
        let existing: Option<StoredOp> = sqlx::query_as(
            "SELECT request,consumed,file_id,revision FROM note_operations WHERE scope=$1 AND operation=$2",
        ).bind(scope).bind(op).fetch_optional(&mut *db).await?;
        if let Some((stored, consumed, file, revision)) = existing {
            if stored.as_deref() != Some(request) { return Err(Error::Conflict); }
            return match (consumed, file, revision) {
                (true, Some(id), Some(rev)) => Ok(Some(Receipt { id, revision: rev, operation: op.to_vec() })),
                _ => Err(Error::Conflict),
            };
        }
        let restrictions = crypto::tag(&self.app.config, ("restrictions", &self.source))?;
        let deadline = self.source.expires_at.min(self.source.verified_at + chrono::Duration::hours(24));
        let inserted = sqlx::query(
            "INSERT INTO note_operations(scope,operation,expires_at,restrictions,request)
             SELECT scope,$2,$3,$4,$5 FROM note_scopes
             WHERE scope=$1 AND purged_at<$6 AND $3>clock_timestamp()
             ON CONFLICT(scope,operation) DO NOTHING",
        ).bind(scope).bind(op).bind(deadline).bind(restrictions).bind(request)
            .bind(self.source.verified_at).execute(&mut *db).await?;
        if inserted.rows_affected() != 1 { return Err(Error::Conflict); }
        Ok(None)
    }
    async fn finish(&self, db: &mut PgConnection, scope: &[u8], op: &[u8], id: Uuid, revision: i64) -> Result<()> {
        let done = sqlx::query(
            "UPDATE note_operations SET consumed=true,file_id=$3,revision=$4
             WHERE scope=$1 AND operation=$2 AND NOT consumed",
        ).bind(scope).bind(op).bind(id).bind(revision).execute(&mut *db).await?;
        if done.rows_affected() != 1 { return Err(Error::Conflict); }
        Ok(())
    }
    async fn begin(&self, operation: Uuid, payload: impl Serialize) -> Result<std::result::Result<Mutation<'_>, Receipt>> {
        let scope = self.audience.scope.key(&self.app.config)?;
        self.audience.verify(self.app).await?;
        let op = crypto::tag(&self.app.config, ("operation", &scope, operation))?;
        let request = crypto::tag(&self.app.config, ("request", &scope, &op, payload))?;
        let mut tx = self.app.db.begin().await?;
        lock(&mut tx, &scope).await?;
        let w = self.audience.live(self.app, &mut tx).await?;
        self.audience.workspace_publisher(self.app, &mut tx).await?;
        let now = clock(&mut tx).await?;
        if !self.audience.source_live(&self.source, now)
            || !self.audience.permits(self.app, &w, std::slice::from_ref(&self.source), now)
        {
            return Err(Error::Denied);
        }
        if let Some(receipt) = self.claim(&mut tx, &scope, &op, &request).await? { return Ok(Err(receipt)); }
        Ok(Ok(Mutation { scope, op, tx, w, now }))
    }
    pub(crate) async fn list(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<Page<File>> {
        let limit = limit.unwrap_or(50);
        if !(1..=100).contains(&limit) { return Err(Error::Invalid); }
        let mut files = self.audience.search(self.app, "").await?;
        if let Some(cursor) = cursor { files.retain(|f| f.path.as_str() > cursor); }
        let next = (files.len() > limit).then(|| files[limit - 1].path.clone());
        files.truncate(limit);
        Ok(Page { items: files, next })
    }
    pub(crate) async fn read(&self, path: &str) -> Result<Option<File>> {
        self.audience.read(self.app, path).await
    }
    pub(crate) async fn history(&self, id: Uuid, cursor: Option<i64>, limit: Option<usize>) -> Result<Page<Version>> {
        let limit = limit.unwrap_or(50);
        if !(1..=100).contains(&limit) { return Err(Error::Invalid); }
        let files = self.audience.search(self.app, "").await?;
        let Some(file) = files.into_iter().find(|f| f.id == id) else {
            return Ok(Page { items: Vec::new(), next: None });
        };
        let mut versions: Vec<Version> = std::iter::once(file.current).chain(file.history).collect();
        if let Some(cursor) = cursor { versions.retain(|v| v.revision < cursor); }
        let next = (versions.len() > limit).then(|| versions[limit - 1].revision.to_string());
        versions.truncate(limit);
        Ok(Page { items: versions, next })
    }
    pub(crate) async fn create(&self, operation: Uuid, path: &str, draft: Draft) -> Result<Receipt> {
        let quotas = self.app.config.notes;
        if !valid_path(path) || !draft.valid_with(quotas) { return Err(Error::Invalid); }
        let payload = (path, &draft.title, &draft.markdown, &draft.link, None::<(Uuid, i64)>, draft.expires_at.timestamp_micros());
        let mut m = match self.begin(operation, payload).await? { Ok(m) => m, Err(r) => return Ok(r) };
        let files = load(self.app, &mut m.tx, &m.scope).await?;
        if files.iter().any(|f| f.path == path) || files.len() >= quotas.files { return Err(Error::Conflict); }
        let sources = vec![self.source.clone()];
        let expires_at = draft.expires_at;
        if expires_at <= m.now || !self.audience.permits(self.app, &m.w, &sources, m.now) {
            return Err(Error::Denied);
        }
        let version = Version { origins: vec![], revision: 1, title: draft.title, markdown: draft.markdown,
            link: draft.link, sources, updated_at: m.now, expires_at };
        let (id, revision) = store(self.app, &mut m.tx, &m.scope, path, None, version).await?;
        self.finish(&mut m.tx, &m.scope, &m.op, id, revision).await?;
        m.tx.commit().await?;
        Ok(Receipt { id, revision, operation: m.op })
    }
    pub(crate) async fn update(&self, operation: Uuid, path: &str, expected: (Uuid, i64), draft: Draft) -> Result<Receipt> {
        let quotas = self.app.config.notes;
        if !valid_path(path) || !draft.valid_with(quotas) { return Err(Error::Invalid); }
        let payload = (path, &draft.title, &draft.markdown, &draft.link, Some(expected), draft.expires_at.timestamp_micros());
        let mut m = match self.begin(operation, payload).await? { Ok(m) => m, Err(r) => return Ok(r) };
        let files = load(self.app, &mut m.tx, &m.scope).await?;
        let Some(old) = files.into_iter().find(|f| f.path == path) else { return Err(Error::Conflict); };
        if (old.id, old.current.revision) != expected { return Err(Error::Conflict); }
        if !self.audience.permits(self.app, &m.w, &old.current.sources, m.now) { return Err(Error::Denied); }
        let mut sources = vec![self.source.clone()];
        let mut expires_at = draft.expires_at;
        for s in &old.current.sources {
            if !sources.contains(s) { sources.push(s.clone()); }
        }
        expires_at = expires_at.min(old.current.expires_at);
        if sources.len() > quotas.sources || expires_at <= m.now
            || !self.audience.permits(self.app, &m.w, &sources, m.now) {
            return Err(Error::Denied);
        }
        let version = Version { origins: vec![], revision: 1, title: draft.title, markdown: draft.markdown,
            link: draft.link, sources, updated_at: m.now, expires_at };
        let (id, revision) = store(self.app, &mut m.tx, &m.scope, path, Some(old), version).await?;
        self.finish(&mut m.tx, &m.scope, &m.op, id, revision).await?;
        m.tx.commit().await?;
        Ok(Receipt { id, revision, operation: m.op })
    }
    pub(crate) async fn move_file(&self, operation: Uuid, from: &str, to: &str, expected: (Uuid, i64)) -> Result<Receipt> {
        if !valid_path(from) || !valid_path(to) || from == to { return Err(Error::Invalid); }
        let quotas = self.app.config.notes;
        let mut m = match self.begin(operation, (from, to, expected)).await? { Ok(m) => m, Err(r) => return Ok(r) };
        let files = load(self.app, &mut m.tx, &m.scope).await?;
        let Some(old) = files.iter().find(|f| f.path == from).cloned() else { return Err(Error::Conflict); };
        if (old.id, old.current.revision) != expected { return Err(Error::Conflict); }
        if !self.audience.permits(self.app, &m.w, &old.current.sources, m.now) { return Err(Error::Denied); }
        if files.iter().any(|f| f.path == to) || old.history.len() + 2 > quotas.revisions {
            return Err(Error::Conflict);
        }
        let old_key = crypto::path_key(&self.app.config, &m.scope, from)?;
        backfill_revisions(self.app, &mut m.tx, &m.scope, &old, &old_key).await?;
        let new_key = crypto::path_key(&self.app.config, &m.scope, to)?;
        let other: Option<Uuid> = sqlx::query_scalar(
            "SELECT f.id FROM note_files f WHERE f.scope=$1 AND f.path_key=$2 AND f.id<>$3
               AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id)
             LIMIT 1",
        ).bind(&m.scope).bind(&new_key).bind(old.id).fetch_optional(&mut *m.tx).await?;
        if other.is_some() { return Err(Error::Conflict); }
        let mut current = old.current.clone();
        current.revision += 1;
        current.updated_at = m.now;
        let revision = current.revision;
        let sealed = File { id: old.id, path: to.into(), learned_at: old.learned_at,
            current: current.clone(), history: Vec::new() };
        let row = crypto::Row::seal(&self.app.config, &m.scope, &sealed)?;
        let moved = sqlx::query(
            "UPDATE note_files SET revision=$4,expires_at=$5,sealed=$6,path_key=$7,contributors=NULL
             WHERE scope=$1 AND id=$2 AND revision=$3",
        ).bind(&m.scope).bind(old.id).bind(old.current.revision).bind(revision)
            .bind(current.expires_at).bind(row.sealed).bind(&new_key).execute(&mut *m.tx).await?;
        if moved.rows_affected() != 1 { return Err(Error::Conflict); }
        backfill_revisions(self.app, &mut m.tx, &m.scope, &sealed, &new_key).await?;
        self.finish(&mut m.tx, &m.scope, &m.op, old.id, revision).await?;
        m.tx.commit().await?;
        Ok(Receipt { id: old.id, revision, operation: m.op })
    }
    pub(crate) async fn delete(&self, operation: Uuid, path: &str, expected: (Uuid, i64)) -> Result<Receipt> {
        if !valid_path(path) { return Err(Error::Invalid); }
        let mut m = match self.begin(operation, (path, expected)).await? { Ok(m) => m, Err(r) => return Ok(r) };
        let files = load(self.app, &mut m.tx, &m.scope).await?;
        let Some(old) = files.into_iter().find(|f| f.path == path) else { return Err(Error::Conflict); };
        if (old.id, old.current.revision) != expected { return Err(Error::Conflict); }
        if !self.audience.permits(self.app, &m.w, &old.current.sources, m.now) { return Err(Error::Denied); }
        let update = sqlx::query("UPDATE note_files SET path_key=NULL WHERE scope=$1 AND id=$2 AND revision=$3")
            .bind(&m.scope).bind(old.id).bind(old.current.revision).execute(&mut *m.tx).await?;
        if update.rows_affected() != 1 { return Err(Error::Conflict); }
        sqlx::query("INSERT INTO note_deletions(scope,file_id,deleted_at,operation) VALUES ($1,$2,$3,$4)")
            .bind(&m.scope).bind(old.id).bind(m.now).bind(&m.op).execute(&mut *m.tx).await?;
        self.finish(&mut m.tx, &m.scope, &m.op, old.id, old.current.revision).await?;
        m.tx.commit().await?;
        Ok(Receipt { id: old.id, revision: old.current.revision, operation: m.op })
    }
}
