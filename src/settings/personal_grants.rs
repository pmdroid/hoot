//! Encrypted personal OAuth persistence. No public endpoint or plugin can
//! open these grants. A future host route must establish member authorization
//! and opt in a reviewed provider before using this store.
#![allow(
    dead_code,
    reason = "personal OAuth is not exposed until verified provider routing lands"
)]

use super::*;
use crate::broker::{
    personal_oauth::{GrantFence, PersonalBinding, PersonalConsent},
    state_digest,
};
use sqlx::{Postgres, Transaction};

pub(super) struct PersonalStore<'a> {
    app: &'a App,
    binding: PersonalBinding,
    registration: String,
}

/// Only the transaction that persisted a new attempt can send a mutation.
/// A timeout or lost response is an unknown outcome, never a fresh attempt.
pub(super) enum WriteClaim {
    Submit(Uuid),
    LookupOnly(Uuid),
}

pub(super) fn purpose(
    kind: &str,
    workspace_generation: i64,
    member: &str,
    connection: &str,
    registration: &str,
    extra: &str,
) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&(
        "personal-oauth/v1",
        kind,
        workspace_generation,
        member,
        connection,
        registration,
        extra,
    ))?)
}

impl<'a> PersonalStore<'a> {
    pub(super) fn new(app: &'a App, binding: PersonalBinding) -> anyhow::Result<Self> {
        ensure!(
            binding.workspace == app.config.team_id
                && binding.workspace_generation == app.config.generation,
            "wrong personal grant workspace"
        );
        Ok(Self {
            app,
            binding,
            registration: String::new(),
        })
    }

    pub(super) fn for_registration(mut self, registration: String) -> Self {
        self.registration = registration;
        self
    }

    fn purpose(&self, kind: &str, extra: &str) -> anyhow::Result<String> {
        purpose(
            kind,
            self.binding.workspace_generation,
            &self.binding.member,
            &self.binding.connection,
            &self.registration,
            extra,
        )
    }

    async fn lock_connection(&self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<i64> {
        // The workspace lock coordinates with existing settings writers.
        sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR SHARE")
            .bind(&self.binding.workspace)
            .bind(self.binding.workspace_generation)
            .fetch_one(&mut **tx)
            .await?;
        Ok(sqlx::query_scalar("SELECT revision FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3 FOR SHARE")
            .bind(&self.binding.workspace).bind(&self.binding.provider).bind(&self.binding.connection)
            .fetch_one(&mut **tx).await?)
    }

    async fn lock_grant(&self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<GrantFence> {
        let connection_revision = self.lock_connection(tx).await?;
        let b = &self.binding;
        // Never reset or delete the fencing generation. Installation changes
        // invalidate a grant independently of its member-level generation.
        sqlx::query("INSERT INTO personal_plugin_grants(team_id,workspace_generation,actor,plugin_id,connection_id,connection_revision)
            VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
            .bind(&b.workspace).bind(b.workspace_generation).bind(&b.member)
            .bind(&b.provider).bind(&b.connection).bind(connection_revision)
            .execute(&mut **tx).await?;
        let grant_generation = sqlx::query_scalar("SELECT grant_generation FROM personal_plugin_grants
            WHERE team_id=$1 AND workspace_generation=$2 AND actor=$3 AND plugin_id=$4 AND connection_id=$5 FOR UPDATE")
            .bind(&b.workspace).bind(b.workspace_generation).bind(&b.member).bind(&b.provider)
            .bind(&b.connection).fetch_one(&mut **tx).await?;
        Ok(GrantFence {
            connection_revision,
            grant_generation,
        })
    }

    pub(super) async fn fence(&self) -> anyhow::Result<GrantFence> {
        let mut tx = self.app.db.begin().await?;
        let fence = self.lock_grant(&mut tx).await?;
        tx.commit().await?;
        Ok(fence)
    }

    pub(super) async fn persist(&self, pending: PersonalConsent) -> anyhow::Result<()> {
        ensure!(
            pending.binding == self.binding,
            "wrong personal consent binding"
        );
        let mut tx = self.app.db.begin().await?;
        ensure!(
            self.lock_grant(&mut tx).await? == pending.fence,
            "stale personal consent"
        );
        let b = &self.binding;
        let purpose = self.purpose(
            "pending",
            &serde_json::to_string(&(
                &pending.state_digest,
                &pending.browser_session,
                pending.fence.connection_revision,
                pending.expires_at,
            ))?,
        )?;
        let sealed = Bundle::seal(
            &self.app.config,
            &b.provider,
            pending.fence.grant_generation,
            &purpose,
            &pending.verifier,
        )?;
        sqlx::query(
            "DELETE FROM personal_plugin_oauth_pending WHERE expires_at <= clock_timestamp()",
        )
        .execute(&mut *tx)
        .await?;
        let result = sqlx::query("INSERT INTO personal_plugin_oauth_pending
            (state_digest,team_id,workspace_generation,actor,plugin_id,connection_id,browser_session,
             connection_revision,grant_generation,expires_at,key_id,nonce,ciphertext)
            SELECT $1,$2,$3,$4,$5,$6,s.id,$8,$9,to_timestamp($10),$11,$12,$13 FROM dashboard_session s
            WHERE s.id=$7 AND s.team_id=$2 AND s.generation=$3 AND s.actor=$4 AND s.expires_at > clock_timestamp()
              AND to_timestamp($10) > clock_timestamp()")
            .bind(&pending.state_digest).bind(&b.workspace).bind(b.workspace_generation)
            .bind(&b.member).bind(&b.provider).bind(&b.connection).bind(&pending.browser_session)
            .bind(pending.fence.connection_revision).bind(pending.fence.grant_generation).bind(pending.expires_at as f64)
            .bind(&sealed.key_id).bind(&sealed.nonce).bind(&sealed.ciphertext).execute(&mut *tx).await?;
        ensure!(
            result.rows_affected() == 1,
            "personal consent session expired"
        );
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn consume(
        &self,
        state: &str,
        browser_session: &str,
    ) -> anyhow::Result<Option<PersonalConsent>> {
        if state.len() != 43 {
            return Ok(None);
        }
        let digest = state_digest(state);
        let b = &self.binding;
        #[derive(sqlx::FromRow)]
        struct PendingRow {
            connection_revision: i64,
            expires_at: i64,
            #[sqlx(flatten)]
            sealed: Bundle,
        }
        let row: Option<PendingRow> = sqlx::query_as("DELETE FROM personal_plugin_oauth_pending p
            USING dashboard_session s, workspace w
            WHERE p.state_digest=$1 AND p.team_id=$2 AND p.workspace_generation=$3 AND p.actor=$4
              AND p.plugin_id=$5 AND p.connection_id=$6 AND p.browser_session=$7
              AND s.id=p.browser_session AND s.team_id=p.team_id AND s.generation=p.workspace_generation AND s.actor=p.actor
              AND w.team_id=p.team_id AND w.generation=p.workspace_generation
              AND s.expires_at > clock_timestamp() AND p.expires_at > clock_timestamp()
            RETURNING p.connection_revision,extract(epoch FROM p.expires_at)::bigint AS expires_at,
                      p.grant_generation AS revision,p.key_id,p.nonce,p.ciphertext")
            .bind(&digest).bind(&b.workspace).bind(b.workspace_generation).bind(&b.member)
            .bind(&b.provider).bind(&b.connection).bind(browser_session)
            .fetch_optional(&self.app.db).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let purpose = self.purpose(
            "pending",
            &serde_json::to_string(&(
                &digest,
                browser_session,
                row.connection_revision,
                row.expires_at,
            ))?,
        )?;
        Ok(Some(PersonalConsent {
            state_digest: digest,
            binding: b.clone(),
            browser_session: browser_session.to_owned(),
            fence: GrantFence {
                connection_revision: row.connection_revision,
                grant_generation: row.sealed.revision,
            },
            expires_at: row.expires_at,
            verifier: Zeroizing::new(row.sealed.open(&self.app.config, &b.provider, &purpose)?),
        }))
    }

    // The caller validates provider user/org, current Slack access, and the
    // connection's declared operation. A successful write only seals a grant.
    pub(super) async fn replace(
        &self,
        expected: GrantFence,
        grant: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut tx = self.app.db.begin().await?;
        self.replace_inner(&mut tx, expected, grant).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn save_consent(
        &self,
        expected: GrantFence,
        grant: &str,
        browser_session: &str,
    ) -> anyhow::Result<()> {
        let mut tx = self.app.db.begin().await?;
        self.lock_connection(&mut tx).await?;
        sqlx::query(
            "SELECT 1 FROM dashboard_session WHERE id=$1 AND team_id=$2
            AND generation=$3 AND actor=$4 AND expires_at > clock_timestamp() FOR SHARE",
        )
        .bind(browser_session)
        .bind(&self.binding.workspace)
        .bind(self.binding.workspace_generation)
        .bind(&self.binding.member)
        .fetch_one(&mut *tx)
        .await?;
        self.replace_inner(&mut tx, expected, Some(grant)).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn replace_inner(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        expected: GrantFence,
        grant: Option<&str>,
    ) -> anyhow::Result<()> {
        let actual = self.lock_grant(tx).await?;
        ensure!(actual == expected, "personal grant changed");
        let revision = actual
            .grant_generation
            .checked_add(1)
            .context("personal grant generation overflow")?;
        let b = &self.binding;
        let purpose = self.purpose("grant", &actual.connection_revision.to_string())?;
        let sealed = grant
            .map(|raw| Bundle::seal(&self.app.config, &b.provider, revision, &purpose, raw))
            .transpose()?;
        sqlx::query("UPDATE personal_plugin_grants SET connection_revision=$6,grant_generation=$7,key_id=$8,nonce=$9,ciphertext=$10
            WHERE team_id=$1 AND workspace_generation=$2 AND actor=$3 AND plugin_id=$4 AND connection_id=$5")
            .bind(&b.workspace).bind(b.workspace_generation).bind(&b.member).bind(&b.provider).bind(&b.connection)
            .bind(actual.connection_revision).bind(revision).bind(sealed.as_ref().map(|s| s.key_id.as_str()))
            .bind(sealed.as_ref().map(|s| s.nonce.as_slice())).bind(sealed.as_ref().map(|s| s.ciphertext.as_slice()))
            .execute(&mut **tx).await?;
        Ok(())
    }

    /// This is the durable send boundary, not a substitute for channel and
    /// operation authorization. The host must derive the receipt and digest
    /// from its own authorized operation, not from plugin/model/tool input.
    pub(super) async fn claim_write(
        &self,
        expected: GrantFence,
        receipt: Uuid,
        operation_digest: &str,
    ) -> anyhow::Result<WriteClaim> {
        ensure!(
            !receipt.is_nil()
                && operation_digest.len() == 64
                && operation_digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid personal write claim"
        );
        let b = &self.binding;
        let mut tx = self.app.db.begin().await?;
        ensure!(
            self.lock_grant(&mut tx).await? == expected,
            "personal grant changed"
        );
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM personal_plugin_grants
                WHERE team_id=$1 AND workspace_generation=$2 AND actor=$3 AND plugin_id=$4
                  AND connection_id=$5 AND connection_revision=$6 AND key_id IS NOT NULL)",
        )
        .bind(&b.workspace)
        .bind(b.workspace_generation)
        .bind(&b.member)
        .bind(&b.provider)
        .bind(&b.connection)
        .bind(expected.connection_revision)
        .fetch_one(&mut *tx)
        .await?;
        ensure!(current, "personal grant unavailable");
        let resource = Uuid::new_v4();
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO personal_plugin_write_claims
             (team_id,workspace_generation,receipt,actor,plugin_id,connection_id,
              connection_revision,grant_generation,operation_digest,resource)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
             ON CONFLICT (team_id,workspace_generation,receipt) DO NOTHING RETURNING resource",
        )
        .bind(&b.workspace)
        .bind(b.workspace_generation)
        .bind(receipt)
        .bind(&b.member)
        .bind(&b.provider)
        .bind(&b.connection)
        .bind(expected.connection_revision)
        .bind(expected.grant_generation)
        .bind(operation_digest)
        .bind(resource)
        .fetch_optional(&mut *tx)
        .await?;
        let result = match inserted {
            Some(resource) => WriteClaim::Submit(resource),
            None => WriteClaim::LookupOnly(
                sqlx::query_scalar(
                    "SELECT resource FROM personal_plugin_write_claims
                 WHERE team_id=$1 AND workspace_generation=$2 AND receipt=$3 AND actor=$4
                   AND plugin_id=$5 AND connection_id=$6 AND connection_revision=$7
                   AND grant_generation=$8 AND operation_digest=$9",
                )
                .bind(&b.workspace)
                .bind(b.workspace_generation)
                .bind(receipt)
                .bind(&b.member)
                .bind(&b.provider)
                .bind(&b.connection)
                .bind(expected.connection_revision)
                .bind(expected.grant_generation)
                .bind(operation_digest)
                .fetch_optional(&mut *tx)
                .await?
                .context("personal write claim does not match")?,
            ),
        };
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn read(&self) -> anyhow::Result<Option<(GrantFence, Zeroizing<String>)>> {
        let b = &self.binding;
        #[derive(sqlx::FromRow)]
        struct GrantRow {
            connection_revision: i64,
            #[sqlx(flatten)]
            sealed: Bundle,
        }
        let row: Option<GrantRow> = sqlx::query_as("SELECT g.connection_revision,g.grant_generation AS revision,g.key_id,g.nonce,g.ciphertext
            FROM personal_plugin_grants g JOIN workspace w USING(team_id)
            JOIN plugin_settings p USING(team_id,plugin_id,connection_id)
            WHERE g.team_id=$1 AND g.workspace_generation=$2 AND w.generation=g.workspace_generation
              AND g.actor=$3 AND g.plugin_id=$4 AND g.connection_id=$5
              AND p.revision=g.connection_revision AND g.key_id IS NOT NULL")
            .bind(&b.workspace).bind(b.workspace_generation).bind(&b.member).bind(&b.provider).bind(&b.connection)
            .fetch_optional(&self.app.db).await?;
        row.map(|row| {
            let fence = GrantFence {
                connection_revision: row.connection_revision,
                grant_generation: row.sealed.revision,
            };
            let purpose = self.purpose("grant", &row.connection_revision.to_string())?;
            Ok((
                fence,
                Zeroizing::new(row.sealed.open(&self.app.config, &b.provider, &purpose)?),
            ))
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn personal_write_spends_receipt_once_and_binds_exact_operation(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let app = crate::fixtures::app(db.clone()).await;
        sqlx::query("INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,settings,updated_by)
            VALUES ('T1','fixture','shared',1,repeat('a',64),'{}','U1')")
            .execute(&db).await?;
        let binding = PersonalBinding {
            workspace: "T1".into(),
            workspace_generation: 1,
            member: "U1".into(),
            provider: "fixture".into(),
            connection: "shared".into(),
        };
        let store = PersonalStore::new(&app, binding.clone())?;
        let receipt = Uuid::new_v4();
        let digest = "a".repeat(64);
        assert!(
            store
                .claim_write(store.fence().await?, receipt, &digest)
                .await
                .is_err()
        );
        store
            .replace(store.fence().await?, Some("local test credential"))
            .await?;
        let fence = store.fence().await?;
        let (a, b) = tokio::join!(
            store.claim_write(fence, receipt, &digest),
            store.claim_write(fence, receipt, &digest)
        );
        let resource = match (a?, b?) {
            (WriteClaim::Submit(id), WriteClaim::LookupOnly(same))
            | (WriteClaim::LookupOnly(same), WriteClaim::Submit(id))
                if id == same =>
            {
                id
            }
            _ => anyhow::bail!(
                "concurrent claims authorized an extra submission or changed resource"
            ),
        };
        assert!(
            matches!(store.claim_write(fence, receipt, &digest).await?, WriteClaim::LookupOnly(id) if id == resource)
        );
        assert!(
            store
                .claim_write(fence, receipt, &"b".repeat(64))
                .await
                .is_err()
        );
        let other = PersonalStore::new(
            &app,
            PersonalBinding {
                member: "U2".into(),
                ..binding
            },
        )?;
        other
            .replace(other.fence().await?, Some("other actor fixture"))
            .await?;
        assert!(
            other
                .claim_write(other.fence().await?, receipt, &digest)
                .await
                .is_err()
        );
        store.replace(fence, None).await?;
        assert!(store.claim_write(fence, receipt, &digest).await.is_err());
        store
            .replace(store.fence().await?, Some("relinked actor fixture"))
            .await?;
        assert!(
            store
                .claim_write(store.fence().await?, receipt, &digest)
                .await
                .is_err()
        );
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn personal_grants_are_encrypted_bound_and_single_use(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let app = crate::fixtures::app(db.clone()).await;
        sqlx::query("INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,settings,updated_by)
            VALUES ('T1','fixture','shared',1,repeat('a',64),'{}','U1')")
            .execute(&db).await?;
        sqlx::query(
            "INSERT INTO dashboard_session(id,actor,team_id,team_name,generation)
            VALUES ('s1','U1','T1','Team',1),('s2','U1','T1','Team',1),('s3','U2','T1','Team',1)",
        )
        .execute(&db)
        .await?;
        let binding = PersonalBinding {
            workspace: "T1".into(),
            workspace_generation: 1,
            member: "U1".into(),
            provider: "fixture".into(),
            connection: "shared".into(),
        };
        let first =
            PersonalStore::new(&app, binding.clone())?.for_registration("registration-a".into());
        let other = PersonalStore::new(
            &app,
            PersonalBinding {
                member: "U2".into(),
                ..binding.clone()
            },
        )?;
        let fence = first.fence().await?;
        let now = chrono::Utc::now().timestamp();
        let (pending, proof) = PersonalConsent::new(binding.clone(), "s1".into(), fence, now)?;
        first.persist(pending).await?;
        assert!(other.consume(&proof.state, "s3").await?.is_none());
        assert!(first.consume(&proof.state, "s2").await?.is_none());
        let (a, b) = tokio::join!(
            first.consume(&proof.state, "s1"),
            first.consume(&proof.state, "s1")
        );
        let (a, b) = (a?, b?);
        assert_ne!(a.is_some(), b.is_some());
        let permit =
            a.or(b)
                .unwrap()
                .authorize_exchange(&proof.state, &binding, "s1", fence, now)?;
        permit.commit_guard(&binding, fence)?;
        assert!(
            first
                .save_consent(fence, "wrong-session-token", "s3")
                .await
                .is_err()
        );
        assert!(
            first
                .save_consent(fence, "sensitive-fixture-token", "s1")
                .await
                .is_ok()
        );
        assert!(first.replace(fence, Some("stale-token")).await.is_err());
        assert!(other.read().await?.is_none());
        let (active_fence, value) = first.read().await?.unwrap();
        assert_eq!(value.as_str(), "sensitive-fixture-token");
        let raw: Vec<u8> =
            sqlx::query_scalar("SELECT ciphertext FROM personal_plugin_grants WHERE actor='U1'")
                .fetch_one(&db)
                .await?;
        assert!(!String::from_utf8_lossy(&raw).contains("sensitive-fixture-token"));
        first.replace(active_fence, None).await?;
        assert!(first.read().await?.is_none());
        assert!(
            first
                .replace(active_fence, Some("resurrected-token"))
                .await
                .is_err()
        );
        let next = first.fence().await?;
        first.replace(next, Some("relinked-token")).await?;
        sqlx::query("UPDATE plugin_settings SET revision=2 WHERE plugin_id='fixture'")
            .execute(&db)
            .await?;
        assert!(first.read().await?.is_none());
        assert!(
            first
                .replace(next, Some("stale-installation"))
                .await
                .is_err()
        );
        Ok(())
    }
}
