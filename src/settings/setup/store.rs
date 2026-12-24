//! Shared settings state. PostgreSQL is the only production store, so every
//! replica sees the same values, candidates and read budget. `Memory` mirrors
//! its rules for offline multi-replica tests.
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Map, Value};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    manifest::{AuthKind, Entry},
    values::{Fields, Saved},
};
use crate::{App, auth};

/// Unsaved credentials stay usable for this long after a test.
pub(crate) const CANDIDATE_TTL: Duration = Duration::from_secs(300);
/// Pending tests per dashboard session.
pub(crate) const MAX_CANDIDATES: i64 = 8;
/// Option pages and connection tests per admin per minute.
pub(crate) const READS_PER_MINUTE: i32 = 60;

/// The authenticated admin behind a request.
pub(crate) struct Who<'a> {
    pub session_id: &'a str,
    pub actor: &'a str,
    /// Rechecked under the row lock before a write. `None` only in tests.
    pub session: Option<&'a auth::Session>,
}

pub(crate) struct Candidate {
    pub plugin: String,
    pub connection: String,
    pub choice: String,
    pub schema_revision: String,
    pub fields: Fields,
}

pub(crate) enum Credential {
    Keep,
    Replace(String, Fields),
    Clear(String),
}

pub(crate) enum Change {
    Save {
        schema_revision: String,
        choice: Option<String>,
        values: Map<String, Value>,
        private: Fields,
        credential: Credential,
        /// A tested candidate whose fields are being saved. Consumed once.
        consume: Option<Uuid>,
    },
    Delete,
}

#[derive(Debug)]
pub(crate) enum Refused {
    Invalid,
    Stale,
    Forbidden,
    /// Storage failed. Details stay out of responses.
    Failed,
}

impl From<anyhow::Error> for Refused {
    fn from(_: anyhow::Error) -> Self {
        Self::Failed
    }
}

impl From<sqlx::Error> for Refused {
    fn from(_: sqlx::Error) -> Self {
        Self::Failed
    }
}

#[async_trait]
pub(crate) trait Store: Send + Sync {
    async fn load(&self, entry: &Entry, connection: &str) -> Result<Saved>;
    /// Apply a change if the stored revision is still `expected` (0 when
    /// nothing is stored). Returns the new revision, 0 after a delete.
    async fn commit(
        &self,
        who: &Who<'_>,
        entry: &Entry,
        connection: &str,
        expected: i64,
        change: Change,
    ) -> Result<i64, Refused>;
    /// Slack channels Hoot has been approved for, as `{id, name}`.
    async fn channels(&self) -> Result<Vec<(String, String)>>;
    async fn put_candidate(&self, who: &Who<'_>, candidate: Candidate) -> Result<Option<Uuid>>;
    async fn candidate(&self, who: &Who<'_>, id: Uuid) -> Result<Option<Candidate>>;
    /// Spend one read from the admin's shared per-minute budget.
    async fn allow_read(&self, who: &Who<'_>) -> Result<bool>;
}

fn stored_forms(entry: &Entry) -> impl Iterator<Item = &str> {
    entry
        .auth
        .iter()
        .filter(|c| c.stored_fields())
        .map(|c| c.id.as_str())
}

pub(crate) struct Pg(pub App);

impl Pg {
    fn purpose(id: Uuid) -> String {
        format!("setup-candidate/v1:{id}")
    }
}

#[async_trait]
impl Store for Pg {
    async fn load(&self, entry: &Entry, connection: &str) -> Result<Saved> {
        let app = &self.0;
        if super::shared::bundled(entry) {
            return super::shared::load(app, entry, connection).await;
        }
        let row: Option<(i64, String, Option<String>, Value)> = sqlx::query_as(
            "SELECT p.revision,p.schema_revision,p.auth_choice,p.settings
             FROM plugin_settings p JOIN workspace w USING(team_id)
             WHERE p.team_id=$1 AND w.generation=$2 AND p.plugin_id=$3 AND p.connection_id=$4",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&entry.id)
        .bind(connection)
        .fetch_optional(&app.db)
        .await?;
        let mut saved = Saved::default();
        if let Some((revision, schema, choice, Value::Object(values))) = row {
            saved = Saved {
                revision,
                schema_revision: schema,
                choice,
                values,
                ..Saved::default()
            };
        }
        if let Some(record) = super::super::vault::load(app, &entry.vault_id(), connection).await? {
            saved.private = record.fields;
        }
        for id in stored_forms(entry) {
            if let Some(record) = super::super::vault::load(app, id, connection).await? {
                saved.credentials.insert(id.to_owned(), record.fields);
            }
        }
        let repository_oauth = super::super::grants::bundled_repository_oauth(&entry.id);
        if (repository_oauth || app.setup.registry.revisions.contains_key(&entry.id))
            && entry.auth.iter().any(|a| a.kind == AuthKind::Oauth2)
        {
            if repository_oauth || entry.auth.iter().any(|a| a.oauth.is_some()) {
                saved.details.insert(
                    "callback".into(),
                    Value::String(crate::broker::oauth::redirect_uri(
                        &app.config.public_url,
                        &entry.id,
                    )),
                );
            }
            let connected:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM plugin_grants WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3)")
                .bind(&app.config.team_id).bind(&entry.id).bind(connection).fetch_one(&app.db).await?;
            saved
                .details
                .insert("connected".into(), Value::Bool(connected));
            if connected {
                saved.credentials.insert(entry.id.clone(), Fields::new());
            }
        }
        Ok(saved)
    }

    async fn commit(
        &self,
        who: &Who<'_>,
        entry: &Entry,
        connection: &str,
        expected: i64,
        change: Change,
    ) -> Result<i64, Refused> {
        if super::shared::bundled(entry) {
            return super::shared::commit(&self.0, who, entry, connection, expected, change).await;
        }
        use super::super::vault::replace;
        let app = &self.0;
        let team = &app.config.team_id;
        let mut tx = app.db.begin().await?;
        if let Some(session) = who.session {
            auth::check_write(&mut tx, session)
                .await
                .map_err(|_| Refused::Forbidden)?;
        }
        // One workspace lock orders every settings and vault write, including
        // the first insert, on all replicas.
        sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR UPDATE")
            .bind(team)
            .bind(app.config.generation)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Refused::Forbidden)?;
        if let Some(revision) = app.setup.registry.revisions.get(&entry.id) {
            sqlx::query("SELECT 1 FROM plugin_installations WHERE team_id=$1 AND plugin_id=$2 AND state='enabled' AND revision=$3")
                .bind(team).bind(&entry.id).bind(revision).fetch_optional(&mut *tx).await?.ok_or(Refused::Stale)?;
        }
        let current: i64 = sqlx::query_scalar(
            "SELECT revision FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3",
        )
        .bind(team)
        .bind(&entry.id)
        .bind(connection)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(0);
        if current != expected {
            // Concurrent Connect requests may share a registration. Preserve
            // the first admin's state only for exactly the same settings.
            if let Change::Save { schema_revision, choice, values, private, credential: Credential::Replace(id, fields), .. } = &change
                && current.checked_sub(1) == Some(expected)
                && fields.contains_key("registration_binding")
                && private.is_empty()
                && super::super::vault::load_in(app,&mut tx,id,connection).await?.is_some_and(|r| r.fields == *fields)
                && sqlx::query("SELECT 1 FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3 AND schema_revision=$4 AND auth_choice=$5 AND settings=$6")
                    .bind(team).bind(id).bind(connection).bind(schema_revision).bind(choice).bind(Value::Object(values.clone()))
                    .fetch_optional(&mut *tx).await?.is_some()
            {
                return Ok(current);
            }
            return Err(Refused::Stale);
        }
        let replacing = matches!(
            &change,
            Change::Save {
                credential: Credential::Replace(..) | Credential::Clear(..),
                ..
            }
        );
        let (revision, action) = match change {
            Change::Save {
                schema_revision,
                choice,
                values,
                private,
                credential,
                consume,
            } => {
                let revision = expected + 1;
                if let Some(id) = consume {
                    let used = sqlx::query(
                        "DELETE FROM plugin_setup_candidates WHERE id=$1 AND team_id=$2
                         AND session_id=$3 AND plugin_id=$4 AND connection_id=$5 AND expires_at>now()",
                    )
                    .bind(id)
                    .bind(team)
                    .bind(who.session_id)
                    .bind(&entry.id)
                    .bind(connection)
                    .execute(&mut *tx)
                    .await?;
                    if used.rows_affected() != 1 {
                        return Err(Refused::Stale);
                    }
                }
                sqlx::query(
                    "INSERT INTO plugin_settings
                     (team_id,plugin_id,connection_id,revision,schema_revision,auth_choice,settings,updated_by)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
                     ON CONFLICT (team_id,plugin_id,connection_id) DO UPDATE SET
                       revision=excluded.revision, schema_revision=excluded.schema_revision,
                       auth_choice=excluded.auth_choice, settings=excluded.settings,
                       updated_by=excluded.updated_by, updated_at=now()",
                )
                .bind(team)
                .bind(&entry.id)
                .bind(connection)
                .bind(revision)
                .bind(&schema_revision)
                .bind(&choice)
                .bind(Value::Object(values))
                .bind(who.actor)
                .execute(&mut *tx)
                .await?;
                replace(
                    app,
                    &mut tx,
                    &entry.vault_id(),
                    connection,
                    revision,
                    &private,
                )
                .await?;
                match credential {
                    Credential::Keep => {}
                    Credential::Replace(id, fields) => {
                        replace(app, &mut tx, &id, connection, revision, &fields).await?
                    }
                    Credential::Clear(id) => {
                        replace(app, &mut tx, &id, connection, revision, &Fields::new()).await?
                    }
                }
                (revision, "save")
            }
            Change::Delete => {
                if expected == 0 {
                    return Err(Refused::Stale);
                }
                sqlx::query(
                    "DELETE FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3",
                )
                .bind(team)
                .bind(&entry.id)
                .bind(connection)
                .execute(&mut *tx)
                .await?;
                let none = Fields::new();
                replace(app, &mut tx, &entry.vault_id(), connection, 1, &none).await?;
                for id in stored_forms(entry) {
                    replace(app, &mut tx, id, connection, 1, &none).await?;
                }
                (0, "delete")
            }
        };
        if app.setup.registry.revisions.contains_key(&entry.id)
            || super::super::grants::bundled_repository_oauth(&entry.id)
        {
            sqlx::query("UPDATE workspace SET revision=revision+1 WHERE team_id=$1")
                .bind(team)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE channel_grants SET approved=false WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3 AND origin='plugin'")
                .bind(team).bind(&entry.id).bind(connection).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM plugin_oauth_state WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3")
                .bind(team).bind(&entry.id).bind(connection).execute(&mut *tx).await?;
            if revision == 0 || replacing {
                sqlx::query("DELETE FROM plugin_grants WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3")
                    .bind(team).bind(&entry.id).bind(connection).execute(&mut *tx).await?;
            }
            if revision == 0 {
                replace(app, &mut tx, &entry.id, connection, 1, &Fields::new()).await?;
            }
        }
        crate::audit(
            &mut tx,
            team,
            who.actor,
            &format!("setup.{action}.{}.{connection}", entry.id),
        )
        .await?;
        tx.commit().await?;
        Ok(revision)
    }

    async fn channels(&self) -> Result<Vec<(String, String)>> {
        let app = &self.0;
        Ok(sqlx::query_as(
            "SELECT channel,name FROM channel_settings WHERE team_id=$1 AND generation=$2 ORDER BY name,channel",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_all(&app.db)
        .await?)
    }

    async fn put_candidate(&self, who: &Who<'_>, c: Candidate) -> Result<Option<Uuid>> {
        let app = &self.0;
        let id = Uuid::new_v4();
        let encoded: std::collections::BTreeMap<&str, Zeroizing<String>> = c
            .fields
            .iter()
            .map(|(k, v)| {
                use base64::{Engine, engine::general_purpose::STANDARD};
                (k.as_str(), Zeroizing::new(STANDARD.encode(v.as_slice())))
            })
            .collect();
        let plain = Zeroizing::new(serde_json::to_string(&encoded)?);
        let bundle =
            super::super::Bundle::seal(&app.config, &c.choice, 1, &Self::purpose(id), &plain)?;
        let mut tx = app.db.begin().await?;
        sqlx::query("DELETE FROM plugin_setup_candidates WHERE team_id=$1 AND expires_at<=now()")
            .bind(&app.config.team_id)
            .execute(&mut *tx)
            .await?;
        // Serialize per session so the cap holds across replicas.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
            .bind(format!("setup-candidates:{}", who.session_id))
            .execute(&mut *tx)
            .await?;
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM plugin_setup_candidates WHERE team_id=$1 AND session_id=$2",
        )
        .bind(&app.config.team_id)
        .bind(who.session_id)
        .fetch_one(&mut *tx)
        .await?;
        if pending >= MAX_CANDIDATES {
            return Ok(None);
        }
        sqlx::query(
            "INSERT INTO plugin_setup_candidates
             (id,team_id,session_id,plugin_id,connection_id,auth_choice,schema_revision,expires_at,key_id,nonce,ciphertext)
             VALUES ($1,$2,$3,$4,$5,$6,$7,now()+make_interval(secs=>$8),$9,$10,$11)",
        )
        .bind(id)
        .bind(&app.config.team_id)
        .bind(who.session_id)
        .bind(&c.plugin)
        .bind(&c.connection)
        .bind(&c.choice)
        .bind(&c.schema_revision)
        .bind(CANDIDATE_TTL.as_secs_f64())
        .bind(&bundle.key_id)
        .bind(&bundle.nonce)
        .bind(&bundle.ciphertext)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(id))
    }

    async fn candidate(&self, who: &Who<'_>, id: Uuid) -> Result<Option<Candidate>> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let app = &self.0;
        #[derive(sqlx::FromRow)]
        struct Row {
            plugin_id: String,
            connection_id: String,
            auth_choice: String,
            schema_revision: String,
            key_id: String,
            nonce: Vec<u8>,
            ciphertext: Vec<u8>,
        }
        let Some(row) = sqlx::query_as::<_, Row>(
            "SELECT plugin_id,connection_id,auth_choice,schema_revision,key_id,nonce,ciphertext
             FROM plugin_setup_candidates WHERE id=$1 AND team_id=$2 AND session_id=$3 AND expires_at>now()",
        )
        .bind(id)
        .bind(&app.config.team_id)
        .bind(who.session_id)
        .fetch_optional(&app.db)
        .await?
        else {
            return Ok(None);
        };
        let bundle = super::super::Bundle {
            key_id: row.key_id,
            revision: 1,
            nonce: row.nonce,
            ciphertext: row.ciphertext,
        };
        let plain =
            Zeroizing::new(bundle.open(&app.config, &row.auth_choice, &Self::purpose(id))?);
        let encoded: std::collections::BTreeMap<String, Zeroizing<String>> =
            serde_json::from_str(&plain)?;
        let mut fields = Fields::new();
        for (k, v) in encoded {
            fields.insert(
                k,
                Zeroizing::new(STANDARD.decode(v.as_bytes()).context("candidate")?),
            );
        }
        Ok(Some(Candidate {
            plugin: row.plugin_id,
            connection: row.connection_id,
            choice: row.auth_choice,
            schema_revision: row.schema_revision,
            fields,
        }))
    }

    async fn allow_read(&self, who: &Who<'_>) -> Result<bool> {
        let app = &self.0;
        let reads: i32 = sqlx::query_scalar(
            "WITH old AS (DELETE FROM plugin_setup_reads WHERE team_id=$1 AND window_start < date_trunc('minute', now()) - interval '5 minutes')
             INSERT INTO plugin_setup_reads(team_id,actor,window_start,reads)
             VALUES ($1,$2,date_trunc('minute', now()),1)
             ON CONFLICT (team_id,actor,window_start) DO UPDATE SET reads=plugin_setup_reads.reads+1
             RETURNING reads",
        )
        .bind(&app.config.team_id)
        .bind(who.actor)
        .fetch_one(&app.db)
        .await?;
        Ok(reads <= READS_PER_MINUTE)
    }
}

#[cfg(test)]
pub(crate) mod memory {
    //! Test store with the same revision, candidate and budget rules as `Pg`.
    use std::{collections::BTreeMap, sync::Mutex, time::Instant};

    use super::*;

    #[derive(Default)]
    struct Row {
        revision: i64,
        schema_revision: String,
        choice: Option<String>,
        values: Map<String, Value>,
    }

    struct Pending {
        session: String,
        expires: Instant,
        candidate: Candidate,
    }

    #[derive(Default)]
    struct State {
        rows: BTreeMap<(String, String), Row>,
        /// (vault id, connection) → fields, like plugin_credentials.
        vault: BTreeMap<(String, String), Fields>,
        candidates: BTreeMap<Uuid, Pending>,
        reads: BTreeMap<String, i32>,
        channels: Vec<(String, String)>,
        audit: Vec<String>,
    }

    #[derive(Default)]
    pub(crate) struct Memory(Mutex<State>);

    fn copy(fields: &Fields) -> Fields {
        fields.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    impl Memory {
        pub fn with_channels(channels: &[(&str, &str)]) -> Self {
            let m = Self::default();
            m.0.lock().unwrap().channels = channels
                .iter()
                .map(|(a, b)| ((*a).into(), (*b).into()))
                .collect();
            m
        }

        pub fn audit(&self) -> Vec<String> {
            self.0.lock().unwrap().audit.clone()
        }

        pub fn vault(&self, id: &str, connection: &str) -> Option<Fields> {
            self.0
                .lock()
                .unwrap()
                .vault
                .get(&(id.into(), connection.into()))
                .map(copy)
        }

        pub fn reset_reads(&self) {
            self.0.lock().unwrap().reads.clear();
        }
    }

    #[async_trait]
    impl Store for Memory {
        async fn load(&self, entry: &Entry, connection: &str) -> Result<Saved> {
            let s = self.0.lock().unwrap();
            let mut saved = Saved::default();
            if let Some(row) = s.rows.get(&(entry.id.clone(), connection.into())) {
                saved.revision = row.revision;
                saved.schema_revision = row.schema_revision.clone();
                saved.choice = row.choice.clone();
                saved.values = row.values.clone();
            }
            if let Some(f) = s.vault.get(&(entry.vault_id(), connection.into())) {
                saved.private = copy(f);
            }
            for id in stored_forms(entry) {
                if let Some(f) = s.vault.get(&(id.into(), connection.into())) {
                    saved.credentials.insert(id.into(), copy(f));
                }
            }
            Ok(saved)
        }

        async fn commit(
            &self,
            who: &Who<'_>,
            entry: &Entry,
            connection: &str,
            expected: i64,
            change: Change,
        ) -> Result<i64, Refused> {
            let mut s = self.0.lock().unwrap();
            let key = (entry.id.clone(), connection.to_owned());
            let current = s.rows.get(&key).map_or(0, |r| r.revision);
            if current != expected {
                return Err(Refused::Stale);
            }
            let set = |s: &mut State, id: &str, fields: Fields| {
                let k = (id.to_owned(), connection.to_owned());
                if fields.is_empty() {
                    s.vault.remove(&k);
                } else {
                    s.vault.insert(k, fields);
                }
            };
            let (revision, action) = match change {
                Change::Save {
                    schema_revision,
                    choice,
                    values,
                    private,
                    credential,
                    consume,
                } => {
                    if let Some(id) = consume {
                        let ok = s.candidates.get(&id).is_some_and(|p| {
                            p.session == who.session_id
                                && p.expires > Instant::now()
                                && p.candidate.plugin == entry.id
                                && p.candidate.connection == connection
                        });
                        if !ok {
                            return Err(Refused::Stale);
                        }
                        s.candidates.remove(&id);
                    }
                    let revision = expected + 1;
                    s.rows.insert(
                        key,
                        Row {
                            revision,
                            schema_revision,
                            choice,
                            values,
                        },
                    );
                    set(&mut s, &entry.vault_id(), private);
                    match credential {
                        Credential::Keep => {}
                        Credential::Replace(id, f) => set(&mut s, &id, f),
                        Credential::Clear(id) => set(&mut s, &id, Fields::new()),
                    }
                    (revision, "save")
                }
                Change::Delete => {
                    if expected == 0 {
                        return Err(Refused::Stale);
                    }
                    s.rows.remove(&key);
                    set(&mut s, &entry.vault_id(), Fields::new());
                    for id in stored_forms(entry) {
                        set(&mut s, id, Fields::new());
                    }
                    (0, "delete")
                }
            };
            s.audit
                .push(format!("setup.{action}.{}.{connection}", entry.id));
            Ok(revision)
        }

        async fn channels(&self) -> Result<Vec<(String, String)>> {
            Ok(self.0.lock().unwrap().channels.clone())
        }

        async fn put_candidate(&self, who: &Who<'_>, candidate: Candidate) -> Result<Option<Uuid>> {
            let mut s = self.0.lock().unwrap();
            let now = Instant::now();
            s.candidates.retain(|_, p| p.expires > now);
            let pending = s
                .candidates
                .values()
                .filter(|p| p.session == who.session_id)
                .count() as i64;
            if pending >= MAX_CANDIDATES {
                return Ok(None);
            }
            let id = Uuid::new_v4();
            s.candidates.insert(
                id,
                Pending {
                    session: who.session_id.into(),
                    expires: now + CANDIDATE_TTL,
                    candidate,
                },
            );
            Ok(Some(id))
        }

        async fn candidate(&self, who: &Who<'_>, id: Uuid) -> Result<Option<Candidate>> {
            let s = self.0.lock().unwrap();
            Ok(s.candidates
                .get(&id)
                .filter(|p| p.session == who.session_id && p.expires > Instant::now())
                .map(|p| Candidate {
                    plugin: p.candidate.plugin.clone(),
                    connection: p.candidate.connection.clone(),
                    choice: p.candidate.choice.clone(),
                    schema_revision: p.candidate.schema_revision.clone(),
                    fields: copy(&p.candidate.fields),
                }))
        }

        async fn allow_read(&self, who: &Who<'_>) -> Result<bool> {
            let mut s = self.0.lock().unwrap();
            let n = s.reads.entry(who.actor.into()).or_default();
            *n += 1;
            Ok(*n <= READS_PER_MINUTE)
        }
    }
}
