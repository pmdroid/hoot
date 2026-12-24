//! Encrypted plugin configuration, separate from the existing account grants.
//! Only host code can decrypt a record. Never derive Debug or Serialize here.
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use sqlx::{Executor, Postgres, Transaction};
use zeroize::Zeroizing;

use super::{App, Bundle};

type Fields = BTreeMap<String, Zeroizing<Vec<u8>>>;

pub(super) struct Record {
    pub revision: i64,
    pub fields: Fields,
    pub binding: String,
}

// Bundle binds the workspace, plugin, revision and encryption key ID.
// Include the sorted field set to reject partial records, even if a deleted
// field was optional. Rust sorts the names independently of database collation.
pub(super) fn purpose(connection: &str, field: &str, names: &[&str]) -> Result<String> {
    Ok(serde_json::to_string(&(
        "plugin-fields/v1",
        connection,
        field,
        names,
    ))?)
}

pub(super) async fn load(app: &App, plugin: &str, connection: &str) -> Result<Option<Record>> {
    read(app, &app.db, plugin, connection).await
}

async fn lock(app: &App, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
    // Lock even if this is the first write and no credential rows exist yet.
    sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR UPDATE")
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn load_in(
    app: &App,
    tx: &mut Transaction<'_, Postgres>,
    plugin: &str,
    connection: &str,
) -> Result<Option<Record>> {
    lock(app, tx).await?;
    read(app, &mut **tx, plugin, connection).await
}

async fn read<'e>(
    app: &App,
    db: impl Executor<'e, Database = Postgres>,
    plugin: &str,
    connection: &str,
) -> Result<Option<Record>> {
    #[derive(sqlx::FromRow)]
    struct Field {
        field_name: String,
        #[sqlx(flatten)]
        bundle: Bundle,
    }
    let rows = sqlx::query_as::<_, Field>(
        "SELECT p.field_name,p.revision,p.key_id,p.nonce,p.ciphertext
         FROM plugin_credentials p JOIN workspace w USING(team_id)
         WHERE p.team_id=$1 AND w.generation=$2 AND p.plugin_id=$3 AND p.connection_id=$4",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(plugin)
    .bind(connection)
    .fetch_all(db)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let revision = first.bundle.revision;
    let mut names: Vec<_> = rows.iter().map(|r| r.field_name.as_str()).collect();
    names.sort_unstable();
    let mut fields = Fields::new();
    for row in &rows {
        ensure!(
            row.bundle.revision == revision,
            "mixed credential revisions"
        );
        let aad = purpose(connection, &row.field_name, &names)?;
        let encoded = Zeroizing::new(row.bundle.open(&app.config, plugin, &aad)?);
        let value = Zeroizing::new(STANDARD.decode(encoded.as_bytes())?);
        fields.insert(row.field_name.clone(), value);
    }
    let binding = rows
        .iter()
        .min_by(|a, b| a.field_name.cmp(&b.field_name))
        .map(|row| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&row.bundle.nonce))
        .unwrap_or_default();
    Ok(Some(Record {
        revision,
        fields,
        binding,
    }))
}

/// Caller authorizes the admin and advances the workspace revision within
/// this same transaction. Empty fields remove the entire configuration.
pub(super) async fn replace(
    app: &App,
    tx: &mut Transaction<'_, Postgres>,
    plugin: &str,
    connection: &str,
    revision: i64,
    fields: &Fields,
) -> Result<()> {
    lock(app, tx).await?;
    let names: Vec<_> = fields.keys().map(String::as_str).collect();
    let mut sealed = Vec::with_capacity(fields.len());
    for (field, value) in fields {
        let aad = purpose(connection, field, &names)?;
        // Bundle's API accepts UTF-8. Encode arbitrary binary contents only
        // in memory, then discard that temporary representation.
        let encoded = Zeroizing::new(STANDARD.encode(value.as_slice()));
        let bundle = Bundle::seal(&app.config, plugin, revision, &aad, &encoded)?;
        sealed.push((field, bundle));
    }
    sqlx::query(
        "DELETE FROM plugin_credentials WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3",
    )
    .bind(&app.config.team_id)
    .bind(plugin)
    .bind(connection)
    .execute(&mut **tx)
    .await?;
    for (name, bundle) in sealed {
        sqlx::query(
            "INSERT INTO plugin_credentials
             (team_id,plugin_id,connection_id,field_name,revision,key_id,nonce,ciphertext)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(&app.config.team_id)
        .bind(plugin)
        .bind(connection)
        .bind(name)
        .bind(revision)
        .bind(bundle.key_id)
        .bind(bundle.nonce)
        .bind(bundle.ciphertext)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn binary_fields_are_atomic_and_authenticated(db: sqlx::PgPool) -> Result<()> {
        let app = crate::fixtures::app(db.clone()).await;
        let fields = Fields::from([
            ("file".into(), Zeroizing::new(vec![0, 255, 0, 42])),
            ("secret".into(), Zeroizing::new(b"test-secret".to_vec())),
        ]);
        let mut tx = db.begin().await?;
        replace(&app, &mut tx, "example", "one", 1, &fields).await?;
        let record = load_in(&app, &mut tx, "example", "one").await?.unwrap();
        assert_eq!(record.revision, 1);
        assert!(record.fields == fields);
        tx.commit().await?;
        assert!(load(&app, "example", "two").await?.is_none());
        assert!(load(&app, "other", "one").await?.is_none());

        for (change, plugin, connection) in [
            (
                "UPDATE plugin_credentials SET plugin_id='other'",
                "other",
                "one",
            ),
            (
                "UPDATE plugin_credentials SET connection_id='two'",
                "example",
                "two",
            ),
            ("UPDATE plugin_credentials SET revision=2", "example", "one"),
            (
                "UPDATE plugin_credentials SET field_name='key' WHERE field_name='file'",
                "example",
                "one",
            ),
            (
                "DELETE FROM plugin_credentials WHERE field_name='secret'",
                "example",
                "one",
            ),
            (
                "UPDATE plugin_credentials SET ciphertext=set_byte(ciphertext,0,get_byte(ciphertext,0)#1)",
                "example",
                "one",
            ),
        ] {
            let mut tx = db.begin().await?;
            sqlx::query(change).execute(&mut *tx).await?;
            assert!(load_in(&app, &mut tx, plugin, connection).await.is_err());
            tx.rollback().await?;
        }
        let mut tx = db.begin().await?;
        replace(&app, &mut tx, "example", "one", 2, &Fields::new()).await?;
        tx.commit().await?;
        assert!(load(&app, "example", "one").await?.is_none());
        Ok(())
    }
}
