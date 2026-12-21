//! How `hoot rekey` rebinds the credential rows this module tree owns. Each
//! entry reuses the purpose its own reader and writer use.
use super::{Bundle, grants, native_mcp, personal_grants, personal_oauth, setup, vault};
use crate::{
    Config,
    rekey::{Outcome, Set, Spec, visual},
};
use anyhow::{Context, Result};
use sqlx::{Row, postgres::PgRow};

/// Reseal a `key_id`, `nonce`, `ciphertext` row.
fn bundle(
    config: &Config,
    row: &PgRow,
    provider: &str,
    purpose: &str,
    revision: i64,
) -> Result<Outcome> {
    let stored = Bundle {
        key_id: row.try_get("key_id")?,
        revision,
        nonce: row.try_get("nonce")?,
        ciphertext: row.try_get("ciphertext")?,
    };
    let update = stored.resealed(config, provider, purpose)?.map(|next| {
        vec![
            ("key_id", Set::Text(next.key_id)),
            ("nonce", Set::Bytes(next.nonce)),
            ("ciphertext", Set::Bytes(next.ciphertext)),
        ]
    });
    Ok(Outcome {
        opened: stored.key_id,
        update,
    })
}

pub(crate) fn specs() -> Vec<Spec> {
    vec![
        Spec {
            name: "connection_credentials",
            table: "connection_credentials",
            filter: "t.team_id=$1",
            columns: "t.provider,t.revision,t.key_id,t.nonce,t.ciphertext",
            reseal: |config, row| {
                let provider: &str = row.try_get("provider")?;
                bundle(config, row, provider, "active", row.try_get("revision")?)
            },
        },
        Spec {
            name: "plugin_credentials",
            table: "plugin_credentials",
            filter: "t.team_id=$1",
            // Each field is bound to the full field set of its record.
            columns: "t.plugin_id,t.connection_id,t.field_name,t.revision,t.key_id,t.nonce,t.ciphertext,
                (SELECT array_agg(f.field_name) FROM plugin_credentials f
                 WHERE (f.team_id,f.plugin_id,f.connection_id)=(t.team_id,t.plugin_id,t.connection_id)) AS field_names",
            reseal: |config, row| {
                let plugin: &str = row.try_get("plugin_id")?;
                let field: &str = row.try_get("field_name")?;
                let names: Vec<String> = row.try_get("field_names")?;
                let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
                names.sort_unstable();
                let purpose = vault::purpose(row.try_get("connection_id")?, field, &names)?;
                bundle(config, row, plugin, &purpose, row.try_get("revision")?)
            },
        },
        Spec {
            name: "plugin_grants",
            table: "plugin_grants",
            filter: "t.team_id=$1",
            columns: "t.plugin_id,t.connection_id,t.revision,t.key_id,t.nonce,t.ciphertext",
            reseal: |config, row| {
                let plugin: &str = row.try_get("plugin_id")?;
                let purpose = grants::purpose(row.try_get("connection_id")?)?;
                bundle(config, row, plugin, &purpose, row.try_get("revision")?)
            },
        },
        Spec {
            name: "plugin_oauth_clients",
            table: "plugin_oauth_clients",
            filter: "t.team_id=$1 AND t.generation=$2 AND t.ciphertext IS NOT NULL",
            columns: "t.plugin_id,t.connection_id,t.binding,t.generation,t.key_id,t.nonce,t.ciphertext",
            reseal: |config, row| {
                let plugin: &str = row.try_get("plugin_id")?;
                let purpose = setup::registration::purpose(
                    row.try_get("connection_id")?,
                    row.try_get("binding")?,
                );
                bundle(config, row, plugin, &purpose, row.try_get("generation")?)
            },
        },
        Spec {
            name: "native_mcp_connections",
            table: "native_mcp_connections",
            filter: "t.team_id=$1 AND t.generation=$2 AND t.ciphertext IS NOT NULL",
            columns: "t.id,t.revision,t.endpoint,t.auth,t.generation,t.key_id,t.nonce,t.ciphertext",
            reseal: |config, row| {
                let purpose = native_mcp::credential_purpose(
                    row.try_get("generation")?,
                    row.try_get("id")?,
                    row.try_get("endpoint")?,
                    &row.try_get("auth")?,
                )?;
                bundle(
                    config,
                    row,
                    "native_mcp",
                    &purpose,
                    row.try_get("revision")?,
                )
            },
        },
        Spec {
            name: "personal_plugin_grants",
            table: "personal_plugin_grants",
            filter: "t.team_id=$1 AND t.workspace_generation=$2 AND t.ciphertext IS NOT NULL",
            columns: "t.actor,t.plugin_id,t.connection_id,t.connection_revision,t.grant_generation,
                t.workspace_generation,t.key_id,t.nonce,t.ciphertext",
            reseal: |config, row| {
                let plugin: &str = row.try_get("plugin_id")?;
                // A grant is bound to the registration it was issued for.
                let registration = config
                    .personal_oauth
                    .as_ref()
                    .filter(|_| plugin == personal_oauth::PROVIDER)
                    .context("personal sign-in is not configured")?
                    .registration(&config.public_url)?;
                let revision: i64 = row.try_get("connection_revision")?;
                let purpose = personal_grants::purpose(
                    "grant",
                    row.try_get("workspace_generation")?,
                    row.try_get("actor")?,
                    row.try_get("connection_id")?,
                    &registration,
                    &revision.to_string(),
                )?;
                bundle(
                    config,
                    row,
                    plugin,
                    &purpose,
                    row.try_get("grant_generation")?,
                )
            },
        },
        // The field names below are the ones the approval writers seal with:
        // `setup::mcp_skills` and `native_mcp_approvals`.
        Spec {
            name: "mcp_tool_catalog_approvals",
            table: "mcp_tool_catalog_approvals",
            filter: "t.team_id=$1 AND t.generation=$2",
            columns: "t.id,t.key_id,t.snapshot",
            reseal: |config, row| {
                let id = row.try_get("id")?;
                visual(config, row, "snapshot", id, "external_mcp_tools/v1")
            },
        },
        Spec {
            name: "native_mcp_catalog_approvals",
            table: "native_mcp_catalog_approvals",
            filter: "t.team_id=$1 AND t.generation=$2",
            columns: "t.id,t.key_id,t.snapshot",
            reseal: |config, row| {
                let id = row.try_get("id")?;
                visual(config, row, "snapshot", id, "native_mcp_catalog/v1")
            },
        },
    ]
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Rows written and read back through this module tree's own code, for
    //! the rotation scenario in `pilot::rekey`.
    use super::*;
    use crate::App;
    use zeroize::Zeroizing;

    const BINDING: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    pub(crate) async fn seal(app: &App) -> Result<()> {
        let mut tx = app.db.begin().await?;
        let fields = [("token", "plugin-secret"), ("region", "eu")]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), Zeroizing::new(v.as_bytes().to_vec())))
            .collect();
        vault::replace(app, &mut tx, "example", "shared", 1, &fields).await?;
        tx.commit().await?;
        let grant = Bundle::seal(
            &app.config,
            "example",
            3,
            &grants::purpose("shared")?,
            "grant-secret",
        )?;
        sqlx::query(
            "INSERT INTO plugin_grants(team_id,plugin_id,connection_id,revision,key_id,nonce,ciphertext)
             VALUES($1,'example','shared',3,$2,$3,$4)",
        )
        .bind(&app.config.team_id)
        .bind(grant.key_id)
        .bind(grant.nonce)
        .bind(grant.ciphertext)
        .execute(&app.db)
        .await?;
        let client = Bundle::seal(
            &app.config,
            "example",
            app.config.generation,
            &setup::registration::purpose("shared", BINDING),
            "client-secret",
        )?;
        sqlx::query(
            "INSERT INTO plugin_oauth_clients(team_id,generation,plugin_id,connection_id,binding,key_id,nonce,ciphertext)
             VALUES($1,$2,'example','shared',$3,$4,$5,$6)",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(BINDING)
        .bind(client.key_id)
        .bind(client.nonce)
        .bind(client.ciphertext)
        .execute(&app.db)
        .await?;
        Ok(())
    }

    /// Read everything back with the configuration `app` holds now.
    pub(crate) async fn open(app: &App) -> Result<()> {
        let record = vault::load(app, "example", "shared")
            .await?
            .context("plugin credentials are gone")?;
        anyhow::ensure!(
            record.fields["token"].as_slice() == b"plugin-secret"
                && record.fields["region"].as_slice() == b"eu",
            "plugin credentials changed"
        );
        let grant: Bundle = sqlx::query_as(
            "SELECT revision,key_id,nonce,ciphertext FROM plugin_grants WHERE plugin_id='example'",
        )
        .fetch_one(&app.db)
        .await?;
        anyhow::ensure!(
            grant.open(&app.config, "example", &grants::purpose("shared")?)? == "grant-secret",
            "plugin grant changed"
        );
        let client: Bundle = sqlx::query_as(
            "SELECT generation AS revision,key_id,nonce,ciphertext FROM plugin_oauth_clients
             WHERE plugin_id='example'",
        )
        .fetch_one(&app.db)
        .await?;
        let purpose = setup::registration::purpose("shared", BINDING);
        anyhow::ensure!(
            client.open(&app.config, "example", &purpose)? == "client-secret",
            "client registration changed"
        );
        // The same check `hoot check` and startup run on saved app credentials.
        crate::settings::check(app).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_opens_by_stored_key_id_and_reseals_once() {
        let old = crate::fixtures::config();
        let sealed = Bundle::seal(&old, "sentry", 5, "active", "private-fixture").unwrap();
        assert_eq!(sealed.key_id, "key1");
        // Already current: verified, not rewritten.
        assert!(sealed.resealed(&old, "sentry", "active").unwrap().is_none());

        let ring = crate::fixtures::config().rotated("key2", [8; 32], true);
        assert_eq!(
            sealed.open(&ring, "sentry", "active").unwrap(),
            "private-fixture"
        );
        assert!(sealed.resealed(&ring, "sentry", "other").is_err());
        let moved = sealed.resealed(&ring, "sentry", "active").unwrap().unwrap();
        assert_eq!((moved.key_id.as_str(), moved.revision), ("key2", 5));
        assert_ne!(moved.ciphertext, sealed.ciphertext);
        assert!(moved.resealed(&ring, "sentry", "active").unwrap().is_none());

        // After the old key is removed only the moved value opens.
        let retired = crate::fixtures::config().rotated("key2", [8; 32], false);
        assert_eq!(
            moved.open(&retired, "sentry", "active").unwrap(),
            "private-fixture"
        );
        let error = sealed.open(&retired, "sentry", "active").unwrap_err();
        assert_eq!(
            error.to_string(),
            "sealed with encryption key \"key1\", which is not configured"
        );
        // The right ID with the wrong key fails authentication, nothing more.
        let wrong = crate::fixtures::config().rotated("key2", [9; 32], false);
        let error = moved.open(&wrong, "sentry", "active").unwrap_err();
        assert_eq!(error.to_string(), "credential authentication failed");
    }
}
