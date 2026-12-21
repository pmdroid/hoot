//! How `hoot rekey` rebinds thread history, checkpoints, project boards and
//! scheduled prompts. None of these rows records a key ID, so the key that
//! opens a value is found by trying the configured keys in order.
use super::*;
use crate::{
    Config,
    rekey::{Outcome, Set, Spec},
};
use sqlx::{Row, postgres::PgRow};

fn scope(row: &PgRow, access_scope: &str) -> Result<Scope> {
    Ok(Scope {
        team_id: row.try_get("team_id")?,
        generation: row.try_get("generation")?,
        channel: row.try_get("channel")?,
        root: row.try_get("root")?,
        scope_revision: row.try_get("scope_revision")?,
        access_scope: row.try_get(access_scope)?,
    })
}

/// Reseal a value bound to a thread scope and an identity within it.
fn bound(
    config: &Config,
    row: &PgRow,
    column: &'static str,
    access_scope: &str,
    identity: impl Serialize,
) -> Result<Outcome> {
    let scope = scope(row, access_scope)?;
    let sealed: &[u8] = row.try_get(column)?;
    let (opened, plain) = scope.open_with(config, &identity, sealed)?;
    let update = if opened == config.key_id {
        None
    } else {
        let key = config.sealing_key();
        let aad = scope.aad_for(key.id(), &identity)?;
        Some(vec![(column, Set::Bytes(key.seal_joined(&aad, &plain)?))])
    };
    Ok(Outcome {
        opened: opened.to_owned(),
        update,
    })
}

/// The thread columns every scope needs, followed by a spec's own columns.
macro_rules! thread {
    ($rest:literal) => {
        concat!(
            "t.team_id,t.generation,t.channel,t.root,t.scope_revision,",
            $rest
        )
    };
}

pub(crate) fn specs() -> Vec<Spec> {
    vec![
        Spec {
            name: "thread_turns",
            table: "thread_turns",
            filter: "t.team_id=$1 AND t.generation=$2
                     AND (t.expires_at IS NULL OR t.expires_at>clock_timestamp())",
            columns: thread!("t.access_scope,t.run_id,t.seq,t.ts,t.sealed"),
            reseal: |config, row| {
                let run: Uuid = row.try_get("run_id")?;
                let seq: i64 = row.try_get("seq")?;
                let ts: String = row.try_get("ts")?;
                bound(
                    config,
                    row,
                    "sealed",
                    "access_scope",
                    ("turn", run, seq, ts),
                )
            },
        },
        Spec {
            name: "queue_threads.checkpoint",
            table: "queue_threads",
            filter: "t.team_id=$1 AND t.generation=$2 AND t.checkpoint IS NOT NULL
                     AND t.checkpoint_scope IS NOT NULL AND t.checkpoint_format IS NOT NULL
                     AND t.checkpoint_seq IS NOT NULL
                     AND (t.checkpoint_until IS NULL OR t.checkpoint_until>clock_timestamp())",
            columns: thread!(
                "t.checkpoint_scope,t.history_version,t.checkpoint_format,t.checkpoint_seq,t.checkpoint_until,t.checkpoint"
            ),
            reseal: |config, row| {
                let version: Uuid = row.try_get("history_version")?;
                let format: i32 = row.try_get("checkpoint_format")?;
                let through: i64 = row.try_get("checkpoint_seq")?;
                let until: Option<DateTime<Utc>> = row.try_get("checkpoint_until")?;
                let identity = ("checkpoint", version, format, through, until);
                bound(config, row, "checkpoint", "checkpoint_scope", identity)
            },
        },
        Spec {
            name: "queue_threads.project_data",
            table: "queue_threads",
            filter: "t.team_id=$1 AND t.generation=$2 AND t.project_data IS NOT NULL
                     AND t.project_scope IS NOT NULL
                     AND (t.project_until IS NULL OR t.project_until>clock_timestamp())",
            columns: thread!("t.project_scope,t.project_version,t.project_data"),
            reseal: |config, row| {
                let version: Uuid = row.try_get("project_version")?;
                bound(
                    config,
                    row,
                    "project_data",
                    "project_scope",
                    ("project", version),
                )
            },
        },
        Spec {
            name: "thread_wakes",
            table: "thread_wakes",
            filter: "t.team_id=$1 AND t.generation=$2",
            columns: thread!("t.id,t.actor,t.sealed"),
            reseal: |config, row| {
                // The binding names no key, so it is the same before and after.
                let aad = crate::queue::wakes::aad(
                    row.try_get("id")?,
                    row.try_get("team_id")?,
                    row.try_get("generation")?,
                    row.try_get("channel")?,
                    row.try_get("root")?,
                    row.try_get("scope_revision")?,
                    row.try_get("actor")?,
                )?;
                let sealed: &[u8] = row.try_get("sealed")?;
                let (opened, plain) = open_with(config, &aad, sealed)?;
                let update = (opened != config.key_id)
                    .then(|| config.sealing_key().seal_joined(&aad, &plain))
                    .transpose()?
                    .map(|sealed| vec![("sealed", Set::Bytes(sealed))]);
                Ok(Outcome {
                    opened: opened.to_owned(),
                    update,
                })
            },
        },
    ]
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Helpers for the rotation scenario in `pilot::rekey`.
    use super::*;

    /// A scheduled prompt sealed the way `wakes::save` seals it.
    pub(crate) async fn wake(app: &App, channel: &str, root: &str, prompt: &str) -> Result<Uuid> {
        let id = Uuid::new_v4();
        let (scope_revision, access_scope): (i64, Value) = sqlx::query_as(
            "SELECT scope_revision,access_scope FROM thread_turns
             WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 LIMIT 1",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .bind(root)
        .fetch_one(&app.db)
        .await?;
        let aad = crate::queue::wakes::aad(
            id,
            &app.config.team_id,
            app.config.generation,
            channel,
            root,
            scope_revision,
            "U2",
        )?;
        let sealed = seal(app, &aad, prompt.as_bytes())?;
        sqlx::query(
            "INSERT INTO thread_wakes(id,team_id,generation,channel,root,scope_revision,actor,cutoff,access_scope,due_at,sealed)
             VALUES($1,$2,$3,$4,$5,$6,'U2',1,$7,now()+interval '1 day',$8)",
        )
        .bind(id)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .bind(root)
        .bind(scope_revision)
        .bind(access_scope)
        .bind(sealed)
        .execute(&app.db)
        .await?;
        Ok(id)
    }

    /// The stored prompt, opened the way `wakes::enqueue_due` opens it.
    pub(crate) async fn wake_prompt(app: &App, id: Uuid) -> Result<String> {
        let (channel, root, scope_revision, sealed): (String, String, i64, Vec<u8>) =
            sqlx::query_as(
                "SELECT channel,root,scope_revision,sealed FROM thread_wakes WHERE id=$1",
            )
            .bind(id)
            .fetch_one(&app.db)
            .await?;
        let aad = crate::queue::wakes::aad(
            id,
            &app.config.team_id,
            app.config.generation,
            &channel,
            &root,
            scope_revision,
            "U2",
        )?;
        Ok(String::from_utf8(open(app, &aad, &sealed)?.to_vec())?)
    }

    /// The private audience of one requester in one thread.
    pub(crate) fn audience(app: &App, actor: &str) -> Result<Value> {
        Scope {
            team_id: app.config.team_id.clone(),
            generation: app.config.generation,
            channel: "C1".into(),
            root: "100.000001".into(),
            scope_revision: 1,
            access_scope: serde_json::json!(["shared", 1]),
        }
        .requester(app, actor)
    }
}
