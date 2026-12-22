//! PostgreSQL store for the plugin broker and the generic plugin OAuth routes.
//! Credential fields reuse the encrypted `plugin_credentials` vault. Grants
//! are sealed with the workspace key and bound to the plugin and connection.
use super::*;
use crate::broker::{
    self, Broker,
    store::{Fields, GrantLock, Outcome, Pending, Receipt, Store},
};
use axum::{
    extract::{Path, Query},
    response::Redirect,
};
use sqlx::{Postgres, Transaction};

pub(crate) struct PgStore(pub App);

fn purpose(connection: &str) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&("plugin-grant/v1", connection))?)
}

/// Binds a pending sign-in's sealed PKCE verifier to its own row.
fn verifier_purpose(digest: &str, connection: &str, session: &str) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&(
        "plugin-oauth-state/verifier/v1",
        digest,
        connection,
        session,
    ))?)
}

const SELECT_GRANT: &str = "SELECT g.revision,g.key_id,g.nonce,g.ciphertext
     FROM plugin_grants g JOIN workspace w USING(team_id)
     WHERE g.team_id=$1 AND w.generation=$2 AND g.plugin_id=$3 AND g.connection_id=$4";

impl PgStore {
    async fn upsert(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        plugin: &str,
        connection: &str,
        previous: Option<i64>,
        value: &str,
    ) -> anyhow::Result<()> {
        let revision = previous.map_or(1, |r| r + 1);
        let sealed = Bundle::seal(
            &self.0.config,
            plugin,
            revision,
            &purpose(connection)?,
            value,
        )?;
        sqlx::query(
            "INSERT INTO plugin_grants(team_id,plugin_id,connection_id,revision,key_id,nonce,ciphertext)
             VALUES ($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (team_id,plugin_id,connection_id) DO UPDATE SET revision=excluded.revision,
             key_id=excluded.key_id,nonce=excluded.nonce,ciphertext=excluded.ciphertext,updated_at=now()",
        )
        .bind(&self.0.config.team_id)
        .bind(plugin)
        .bind(connection)
        .bind(revision)
        .bind(sealed.key_id)
        .bind(sealed.nonce)
        .bind(sealed.ciphertext)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub(super) async fn locked(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        plugin: &str,
        connection: &str,
    ) -> anyhow::Result<Option<(i64, Zeroizing<String>)>> {
        let bundle = sqlx::query_as::<_, Bundle>(sqlx::AssertSqlSafe(format!(
            "{SELECT_GRANT} FOR UPDATE OF g"
        )))
        .bind(&self.0.config.team_id)
        .bind(self.0.config.generation)
        .bind(plugin)
        .bind(connection)
        .fetch_optional(&mut **tx)
        .await?;
        bundle
            .map(|b| {
                let value = b.open(&self.0.config, plugin, &purpose(connection)?)?;
                Ok((b.revision, Zeroizing::new(value)))
            })
            .transpose()
    }
}

struct Held {
    store: PgStore,
    tx: Transaction<'static, Postgres>,
    plugin: String,
    connection: String,
    current: Option<(i64, Zeroizing<String>)>,
}

#[async_trait::async_trait]
impl GrantLock for Held {
    fn current(&self) -> Option<&str> {
        self.current.as_ref().map(|(_, v)| v.as_str())
    }
    async fn replace(mut self: Box<Self>, value: &str) -> anyhow::Result<()> {
        let previous = self.current.as_ref().map(|(r, _)| *r);
        let Held {
            store,
            mut tx,
            plugin,
            connection,
            ..
        } = *self;
        store
            .upsert(&mut tx, &plugin, &connection, previous, value)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Store for PgStore {
    async fn settings(&self, plugin: &str, connection: &str) -> anyhow::Result<Value> {
        Ok(sqlx::query_scalar(
            "SELECT settings FROM plugin_settings JOIN workspace USING(team_id)
            WHERE team_id=$1 AND generation=$2 AND plugin_id=$3 AND connection_id=$4",
        )
        .bind(&self.0.config.team_id)
        .bind(self.0.config.generation)
        .bind(plugin)
        .bind(connection)
        .fetch_one(&self.0.db)
        .await?)
    }

    async fn fields(&self, plugin: &str, connection: &str) -> anyhow::Result<Option<Fields>> {
        Ok(vault::load(&self.0, plugin, connection)
            .await?
            .map(|r| r.fields))
    }

    async fn put_state(&self, digest: &str, p: Pending) -> anyhow::Result<()> {
        // Abandoned consents expire after ten minutes. Prune them here.
        sqlx::query("DELETE FROM plugin_oauth_state WHERE expires_at<now()")
            .execute(&self.0.db)
            .await?;
        let sealed = p
            .verifier
            .as_deref()
            .map(|verifier| {
                Bundle::seal(
                    &self.0.config,
                    &p.plugin,
                    0,
                    &verifier_purpose(digest, &p.connection, &p.session)?,
                    verifier,
                )
            })
            .transpose()?;
        let (key_id, nonce, ciphertext) = match sealed {
            Some(sealed) => (
                Some(sealed.key_id),
                Some(sealed.nonce),
                Some(sealed.ciphertext),
            ),
            None => (None, None, None),
        };
        sqlx::query(
            "INSERT INTO plugin_oauth_state
             (state_digest,team_id,generation,plugin_id,connection_id,session_id,writes,
              verifier_key_id,verifier_nonce,verifier_ciphertext,expires_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,to_timestamp($11))",
        )
        .bind(digest)
        .bind(&self.0.config.team_id)
        .bind(self.0.config.generation)
        .bind(&p.plugin)
        .bind(&p.connection)
        .bind(&p.session)
        .bind(p.writes)
        .bind(key_id)
        .bind(nonce)
        .bind(ciphertext)
        .bind(p.expires as f64)
        .execute(&self.0.db)
        .await?;
        Ok(())
    }

    async fn take_state(
        &self,
        digest: &str,
        plugin: &str,
        session: &str,
        _now: i64,
    ) -> anyhow::Result<Option<Pending>> {
        // DELETE .. RETURNING consumes the state atomically across replicas.
        #[derive(sqlx::FromRow)]
        struct Row {
            connection_id: String,
            writes: bool,
            verifier: Option<String>,
            verifier_key_id: Option<String>,
            verifier_nonce: Option<Vec<u8>>,
            verifier_ciphertext: Option<Vec<u8>>,
            expires: i64,
        }
        let row: Option<Row> = sqlx::query_as(
            "DELETE FROM plugin_oauth_state
             WHERE state_digest=$1 AND team_id=$2 AND generation=$3 AND plugin_id=$4
               AND session_id=$5 AND expires_at>now()
             RETURNING connection_id,writes,verifier,verifier_key_id,verifier_nonce,
               verifier_ciphertext,extract(epoch from expires_at)::bigint AS expires",
        )
        .bind(digest)
        .bind(&self.0.config.team_id)
        .bind(self.0.config.generation)
        .bind(plugin)
        .bind(session)
        .fetch_optional(&self.0.db)
        .await?;
        let Some(row) = row else { return Ok(None) };
        // A row written before migration 0091 still carries the plain column
        // for its remaining minutes. New rows are sealed.
        let verifier = match (
            row.verifier_key_id,
            row.verifier_nonce,
            row.verifier_ciphertext,
        ) {
            (Some(key_id), Some(nonce), Some(ciphertext)) => Some(Zeroizing::new(
                Bundle {
                    key_id,
                    revision: 0,
                    nonce,
                    ciphertext,
                }
                .open(
                    &self.0.config,
                    plugin,
                    &verifier_purpose(digest, &row.connection_id, session)?,
                )?,
            )),
            _ => row.verifier.map(Zeroizing::new),
        };
        Ok(Some(Pending {
            plugin: plugin.into(),
            connection: row.connection_id,
            session: session.into(),
            writes: row.writes,
            verifier,
            expires: row.expires,
        }))
    }

    async fn grant(
        &self,
        plugin: &str,
        connection: &str,
    ) -> anyhow::Result<Option<Zeroizing<String>>> {
        let bundle = sqlx::query_as::<_, Bundle>(SELECT_GRANT)
            .bind(&self.0.config.team_id)
            .bind(self.0.config.generation)
            .bind(plugin)
            .bind(connection)
            .fetch_optional(&self.0.db)
            .await?;
        bundle
            .map(|b| {
                Ok(Zeroizing::new(b.open(
                    &self.0.config,
                    plugin,
                    &purpose(connection)?,
                )?))
            })
            .transpose()
    }

    async fn save_grant(&self, plugin: &str, connection: &str, value: &str) -> anyhow::Result<()> {
        let mut tx = self.0.db.begin().await?;
        // A new consent can select a different account. Advance the vault
        // generation with the grants so even reapproval cannot revive old jobs.
        // Token refresh uses Held::replace and keeps the generation.
        let fields = vault::load_in(&self.0, &mut tx, plugin, connection).await?;
        let previous = self.locked(&mut tx, plugin, connection).await?;
        if let Some(fields) = fields {
            let revision: Option<i64> = sqlx::query_scalar(
                "UPDATE workspace SET revision=GREATEST(revision,$3)+1
                 WHERE team_id=$1 AND generation=$2 AND EXISTS (
                     SELECT FROM channel_grants WHERE team_id=$1 AND generation=$2
                     AND plugin_id=$4 AND connection_id=$5 AND origin='plugin')
                 RETURNING revision",
            )
            .bind(&self.0.config.team_id)
            .bind(self.0.config.generation)
            .bind(fields.revision)
            .bind(plugin)
            .bind(connection)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(revision) = revision {
                vault::replace(
                    &self.0,
                    &mut tx,
                    plugin,
                    connection,
                    revision,
                    &fields.fields,
                )
                .await?;
                sqlx::query("UPDATE channel_grants SET approved=false, connection_revision=$5
                            WHERE team_id=$1 AND generation=$2 AND plugin_id=$3 AND connection_id=$4 AND origin='plugin'")
                    .bind(&self.0.config.team_id).bind(self.0.config.generation).bind(plugin).bind(connection).bind(revision)
                    .execute(&mut *tx).await?;
            }
        }
        self.upsert(&mut tx, plugin, connection, previous.map(|(r, _)| r), value)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn lock_grant(
        &self,
        plugin: &str,
        connection: &str,
    ) -> anyhow::Result<Box<dyn GrantLock>> {
        let mut tx = self.0.db.begin().await?;
        let current = self.locked(&mut tx, plugin, connection).await?;
        Ok(Box::new(Held {
            store: PgStore(self.0.clone()),
            tx,
            plugin: plugin.into(),
            connection: connection.into(),
            current,
        }))
    }

    async fn begin_write(&self, r: &Receipt<'_>) -> anyhow::Result<()> {
        let inserted = sqlx::query(
            "INSERT INTO plugin_write_receipts
             (team_id,receipt_id,plugin_id,connection_id,operation,request_digest)
             VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
        )
        .bind(&self.0.config.team_id)
        .bind(r.id)
        .bind(r.plugin)
        .bind(r.connection)
        .bind(r.operation)
        .bind(r.digest)
        .execute(&self.0.db)
        .await?;
        ensure!(inserted.rows_affected() == 1, "write receipt already used");
        Ok(())
    }

    async fn finish_write(&self, receipt: &str, outcome: Outcome) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE plugin_write_receipts SET status=$3,finished_at=now()
             WHERE team_id=$1 AND receipt_id=$2 AND status='started'",
        )
        .bind(&self.0.config.team_id)
        .bind(receipt)
        .bind(outcome.as_str())
        .execute(&self.0.db)
        .await?;
        Ok(())
    }
}

pub(super) async fn test_keys(
    app: &App,
    plugin: &str,
    key: &str,
    site: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !crate::registry::disabled(app, plugin).await?,
        "inactive plugin"
    );
    let broker = Broker::new(
        broker::Registry::bundled(),
        std::sync::Arc::new(PgStore(app.clone())),
        app.http.clone(),
    )
    .scoped(&json!({"site":site}))
    .paired(plugin, key)?;
    #[cfg(test)]
    let broker = match &app.broker_endpoint {
        Some(url) => broker.with_rewrite(url),
        None => broker,
    };
    let operation = app
        .setup
        .registry
        .entry(plugin)
        .and_then(|entry| entry.test_operation())
        .ok_or_else(|| anyhow::anyhow!("missing setup test"))?;
    broker.validate_keys(plugin, operation).await
}

async fn broker(app: &App, plugin: &str) -> Result<Broker, ApiError> {
    let snapshot = crate::registry::load(app, None).await?;
    let release = snapshot.installed.get(plugin).ok_or_else(stale)?;
    Ok(release.broker(app, plugin, None))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    #[serde(default)]
    connection: Option<String>,
    writes: bool,
    #[serde(default)]
    redirect: bool,
}

fn plugin_id(raw: &str) -> Result<&str, ApiError> {
    let ok = !raw.is_empty()
        && raw.len() <= 48
        && raw.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some(raw)
        .ok_or_else(|| ApiError::bad("Unknown plugin."))
}

/// Start OAuth consent for a plugin whose access declaration uses OAuth.
pub(super) async fn start(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<Start>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let plugin = plugin_id(&plugin)?;
    let connection = req.connection.as_deref().unwrap_or(broker::SHARED);
    let url = broker::oauth::start(
        &broker(&app, plugin).await?,
        plugin,
        connection,
        &session.id,
        req.writes,
        &app.config.public_url,
    )
    .await
    .map_err(|_| ApiError::bad("Configure this plugin's OAuth client in Apps first."))?;
    if req.redirect {
        return login(&app, plugin, &session.id, url).await;
    }
    Ok(Json(json!({"url": url.as_str()})))
}

pub(super) async fn login(
    app: &App,
    plugin: &str,
    session_id: &str,
    mut url: url::Url,
) -> Response {
    let mut state = None;
    let pairs: Vec<_> = url
        .query_pairs()
        .filter_map(|(k, v)| {
            if k == "state" {
                state = Some(v.into_owned());
                None
            } else {
                Some((k.into_owned(), v.into_owned()))
            }
        })
        .collect();
    let state = state.ok_or_else(stale)?;
    url.query_pairs_mut().clear().extend_pairs(pairs);
    sqlx::query("UPDATE plugin_oauth_state SET login_url=$1 WHERE state_digest=$2 AND session_id=$3 AND plugin_id=$4 RETURNING 1")
            .bind(url.as_str()).bind(crate::broker::state_digest(&state)).bind(session_id).bind(plugin).fetch_optional(&app.db).await?.ok_or_else(stale)?;
    Ok(Json(
        json!({"location":format!("/api/apps/setup/{plugin}/start/{state}")}),
    ))
}

#[derive(Deserialize)]
pub(super) struct Callback {
    state: Option<String>,
    code: Option<String>,
}

pub(super) async fn callback(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Redirect {
    let Ok(plugin) = plugin_id(&plugin) else {
        return Redirect::to("/?plugin_oauth=failed");
    };
    let done = async {
        let session = auth::require(&app, &headers, false).await?;
        let (state, code) = q.state.zip(q.code).ok_or_else(stale)?;
        broker::oauth::finish(
            &broker(&app, plugin).await?,
            plugin,
            &session.id,
            &state,
            &code,
            &app.config.public_url,
        )
        .await
        .map_err(|_| stale())?;
        let mut tx = app.db.begin().await?;
        audit(
            &mut tx,
            &app.config.team_id,
            &session.actor,
            &format!("plugins.oauth.connect.{plugin}"),
        )
        .await?;
        tx.commit().await?;
        Ok::<_, ApiError>(())
    };
    if done.await.is_ok() {
        Redirect::to(&format!("/?app={plugin}&connect=connected"))
    } else {
        Redirect::to(&format!("/?app={plugin}&connect=failed"))
    }
}

#[cfg(test)]
pub(crate) async fn fixture_fields(app: &App, plugin: &str, revision: i64) -> anyhow::Result<()> {
    let mut tx = app.db.begin().await?;
    let fields = Fields::from([(
        "client_secret".into(),
        Zeroizing::new(b"client-canary".to_vec()),
    )]);
    vault::replace(app, &mut tx, plugin, "shared", revision, &fields).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn paws_service_fields(
    app: &App,
    revision: i64,
) -> anyhow::Result<crate::broker::store::Fields> {
    let record = super::vault::load(app, crate::broker::paws::PLUGIN, crate::broker::SHARED)
        .await?
        .filter(|r| r.revision == revision)
        .context("Paws connection changed")?;
    Ok(record.fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::store::Receipt;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn a_pending_sign_in_keeps_its_verifier_sealed_to_its_own_row(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let store = PgStore(crate::fixtures::app(db.clone()).await);
        sqlx::query("INSERT INTO dashboard_session(id,actor,team_id,team_name,generation) VALUES ('s1','U1','T1','Team',1)")
            .execute(&db)
            .await?;
        let verifier = "pkce-verifier-canary-0123456789abcdefghijkl";
        let pending = |verifier: Option<&str>| Pending {
            plugin: "http_fixture".into(),
            connection: "shared".into(),
            session: "s1".into(),
            writes: false,
            verifier: verifier.map(|v| Zeroizing::new(v.to_owned())),
            expires: chrono::Utc::now().timestamp() + 600,
        };

        let first = "a".repeat(64);
        store.put_state(&first, pending(Some(verifier))).await?;
        let (plain, key_id, nonce, sealed): (Option<String>, String, Vec<u8>, Vec<u8>) =
            sqlx::query_as(
                "SELECT verifier,verifier_key_id,verifier_nonce,verifier_ciphertext
                 FROM plugin_oauth_state WHERE state_digest=$1",
            )
            .bind(&first)
            .fetch_one(&db)
            .await?;
        assert_eq!(plain, None);
        assert_eq!(key_id, store.0.config.key_id);
        assert_eq!(nonce.len(), 24);
        assert!(
            !sealed
                .windows(verifier.len())
                .any(|w| w == verifier.as_bytes())
        );
        let row: String =
            sqlx::query_scalar("SELECT row_to_json(s)::text FROM plugin_oauth_state s")
                .fetch_one(&db)
                .await?;
        assert!(!row.contains(verifier));
        let taken = store
            .take_state(&first, "http_fixture", "s1", 0)
            .await?
            .unwrap();
        assert_eq!(taken.verifier.unwrap().as_str(), verifier);

        // The sealed value opens only for the row it was written for.
        let second = "b".repeat(64);
        store.put_state(&first, pending(Some(verifier))).await?;
        sqlx::query("UPDATE plugin_oauth_state SET state_digest=$2 WHERE state_digest=$1")
            .bind(&first)
            .bind(&second)
            .execute(&db)
            .await?;
        assert!(
            store
                .take_state(&second, "http_fixture", "s1", 0)
                .await
                .is_err()
        );
        store.put_state(&first, pending(Some(verifier))).await?;
        sqlx::query("UPDATE plugin_oauth_state SET connection_id='other' WHERE state_digest=$1")
            .bind(&first)
            .execute(&db)
            .await?;
        assert!(
            store
                .take_state(&first, "http_fixture", "s1", 0)
                .await
                .is_err()
        );

        // A sign-in without PKCE stores nothing, and one started before the
        // sealed columns existed still finishes.
        store.put_state(&first, pending(None)).await?;
        let stored: i64 = sqlx::query_scalar(
            "SELECT num_nonnulls(verifier,verifier_key_id,verifier_nonce,verifier_ciphertext)::bigint
             FROM plugin_oauth_state WHERE state_digest=$1",
        )
        .bind(&first)
        .fetch_one(&db)
        .await?;
        assert_eq!(stored, 0);
        let taken = store
            .take_state(&first, "http_fixture", "s1", 0)
            .await?
            .unwrap();
        assert!(taken.verifier.is_none());
        sqlx::query(
            "INSERT INTO plugin_oauth_state
             (state_digest,team_id,generation,plugin_id,connection_id,session_id,writes,verifier,expires_at)
             VALUES ($1,'T1',1,'http_fixture','shared','s1',false,'earlier',now()+interval '5 minutes')",
        )
        .bind(&second)
        .execute(&db)
        .await?;
        let taken = store
            .take_state(&second, "http_fixture", "s1", 0)
            .await?
            .unwrap();
        assert_eq!(taken.verifier.unwrap().as_str(), "earlier");

        // The rollback drops sign-ins the older binary could not finish,
        // keeps the others, and lets `hoot migrate` apply 0091 again.
        store.put_state(&first, pending(Some(verifier))).await?;
        store.put_state(&second, pending(None)).await?;
        sqlx::raw_sql(include_str!(
            "../../migrations/rollback/0091_plugin_oauth_state_sealed_verifier.sql"
        ))
        .execute(&db)
        .await?;
        let left: Vec<String> =
            sqlx::query_scalar("SELECT state_digest FROM plugin_oauth_state ORDER BY 1")
                .fetch_all(&db)
                .await?;
        assert_eq!(left, std::slice::from_ref(&second));
        let columns: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_name='plugin_oauth_state' AND column_name IN ('verifier_key_id','verifier_nonce','verifier_ciphertext')",
        )
        .fetch_one(&db)
        .await?;
        assert_eq!(columns, 0);
        crate::MIGRATIONS.run(&db).await?;
        store.put_state(&first, pending(Some(verifier))).await?;
        let taken = store
            .take_state(&first, "http_fixture", "s1", 0)
            .await?
            .unwrap();
        assert_eq!(taken.verifier.unwrap().as_str(), verifier);
        Ok(())
    }

    // Same scenarios as the offline broker tests, against PostgreSQL: two
    // App instances model two replicas sharing one database.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn state_is_single_use_and_refresh_serializes_across_replicas(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let a = PgStore(crate::fixtures::app(db.clone()).await);
        let b = PgStore(crate::fixtures::app(db.clone()).await);
        sqlx::query("INSERT INTO dashboard_session(id,actor,team_id,team_name,generation) VALUES ('s1','U1','T1','Team',1)")
            .execute(&db)
            .await?;
        let pending = Pending {
            plugin: "http_fixture".into(),
            connection: "shared".into(),
            session: "s1".into(),
            writes: true,
            verifier: Some(Zeroizing::new("v".repeat(43))),
            expires: chrono::Utc::now().timestamp() + 600,
        };
        let digest = "a".repeat(64);
        a.put_state(&digest, pending).await?;
        assert!(b.take_state(&digest, "other", "s1", 0).await?.is_none());
        assert!(
            b.take_state(&digest, "http_fixture", "s2", 0)
                .await?
                .is_none()
        );
        let taken = b
            .take_state(&digest, "http_fixture", "s1", 0)
            .await?
            .unwrap();
        assert!(taken.writes && taken.verifier.is_some());
        assert!(
            a.take_state(&digest, "http_fixture", "s1", 0)
                .await?
                .is_none()
        );

        a.save_grant("http_fixture", "shared", "first").await?;
        assert_eq!(
            b.grant("http_fixture", "shared").await?.unwrap().as_str(),
            "first"
        );
        assert!(b.grant("http_fixture", "other").await?.is_none());
        assert!(b.grant("key_fixture", "shared").await?.is_none());
        let lock = a.lock_grant("http_fixture", "shared").await?;
        let waiting = tokio::spawn(async move {
            let lock = b.lock_grant("http_fixture", "shared").await.unwrap();
            lock.current().unwrap().to_owned()
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!waiting.is_finished());
        lock.replace("second").await?;
        assert_eq!(waiting.await?, "second");
        let raw: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM plugin_grants")
            .fetch_one(&db)
            .await?;
        assert!(!String::from_utf8_lossy(&raw).contains("second"));

        let receipt = Receipt {
            id: "r1",
            plugin: "http_fixture",
            connection: "shared",
            operation: "create",
            digest: &"d".repeat(64),
        };
        a.begin_write(&receipt).await?;
        assert!(a.begin_write(&receipt).await.is_err());
        a.finish_write("r1", Outcome::Uncertain).await?;
        let status: String =
            sqlx::query_scalar("SELECT status FROM plugin_write_receipts WHERE receipt_id='r1'")
                .fetch_one(&db)
                .await?;
        assert_eq!(status, "uncertain");
        Ok(())
    }
}
