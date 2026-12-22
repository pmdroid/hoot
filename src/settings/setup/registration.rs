//! Reserve before POST, independently of the settings transaction. A crash,
//! timeout or malformed success leaves the reservation for reconciliation.
use super::store::Credential;
use crate::{
    App,
    broker::{Broker, oauth::registration::Request},
    settings::{Bundle, vault},
};
use anyhow::{Context, Result, ensure};
use std::time::Duration;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(sqlx::FromRow)]
struct Reservation {
    binding: String,
    key_id: Option<String>,
    nonce: Option<Vec<u8>>,
    ciphertext: Option<Vec<u8>>,
    recent: bool,
}

/// Binds a stored client registration to its connection and destination.
pub(in crate::settings) fn purpose(connection: &str, binding: &str) -> String {
    format!("oauth-registration/v1/{connection}/{binding}")
}

pub(super) async fn prepare(
    app: &App,
    broker: &Broker,
    plugin: &str,
    connection: &str,
) -> Result<Credential> {
    let request = Request::new(broker, plugin, &app.config.public_url)?;
    if let Some(existing) = vault::load(app, plugin, connection).await? {
        if let Some(binding) = existing.fields.get("registration_binding") {
            ensure!(
                binding.as_slice() == request.binding.as_bytes(),
                "review OAuth destination"
            );
        }
        return Ok(Credential::Keep);
    }
    let team = &app.config.team_id;
    let generation = app.config.generation;
    request.verify().await?;
    let attempt: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO plugin_oauth_clients(team_id,generation,plugin_id,connection_id,binding)
         VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING RETURNING attempt",
    )
    .bind(team)
    .bind(generation)
    .bind(plugin)
    .bind(connection)
    .bind(&request.binding)
    .fetch_optional(&app.db)
    .await?;
    let purpose = purpose(connection, &request.binding);
    let raw = if let Some(attempt) = attempt {
        let raw = request.send().await?;
        let sealed = Bundle::seal(&app.config, plugin, generation, &purpose, &raw)?;
        sqlx::query(
            "UPDATE plugin_oauth_clients SET key_id=$1,nonce=$2,ciphertext=$3
            WHERE team_id=$4 AND attempt=$5 AND ciphertext IS NULL RETURNING 1",
        )
        .bind(sealed.key_id)
        .bind(sealed.nonce)
        .bind(sealed.ciphertext)
        .bind(team)
        .bind(attempt)
        .fetch_one(&app.db)
        .await?;
        raw
    } else {
        // Wait for the winner without holding a pool connection. A stale
        // reservation blocks further POSTs even after the wait ends.
        let wait = async {
            loop {
                let row: Reservation = sqlx::query_as(
                    "SELECT binding,key_id,nonce,ciphertext,started_at > now()-interval '10 seconds' AS recent
                     FROM plugin_oauth_clients WHERE team_id=$1 AND generation=$2 AND plugin_id=$3 AND connection_id=$4")
                    .bind(team).bind(generation).bind(plugin).bind(connection).fetch_one(&app.db).await?;
                ensure!(row.binding == request.binding, "review OAuth destination");
                if let (Some(key_id), Some(nonce), Some(ciphertext)) =
                    (row.key_id, row.nonce, row.ciphertext)
                {
                    let sealed = Bundle {
                        revision: generation,
                        key_id,
                        nonce,
                        ciphertext,
                    };
                    return Ok::<_, anyhow::Error>(Zeroizing::new(sealed.open(
                        &app.config,
                        plugin,
                        &purpose,
                    )?));
                }
                ensure!(row.recent, "reconcile registration");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .context("registration pending")??
    };
    Ok(Credential::Replace(plugin.into(), request.fields(&raw)?))
}
