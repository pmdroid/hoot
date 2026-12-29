//! `hoot rekey`: move long-lived sealed values to the current encryption key.
//!
//! Each table is scanned in small batches. A batch is one transaction that
//! locks its rows, opens each value with whichever configured key sealed it,
//! seals it again under the current key with the same binding, and writes it
//! back. A running server keeps working: it opens either version, because its
//! ring holds both keys, and rows it has locked are skipped and reported as
//! still on the old key. Running the command again continues where it left
//! off, and rows already on the current key are left untouched.
//!
//! The owning modules supply the binding for their own rows, so this module
//! never restates how a value is bound.
use crate::Config;
use anyhow::{Context, Result};
use sqlx::{PgPool, Row, postgres::PgRow};
use std::collections::BTreeMap;
use uuid::Uuid;

const BATCH: i64 = 50;
/// Shown in place of a key ID for a value no configured key can open.
const UNREADABLE: &str = "(unreadable)";

pub(crate) enum Set {
    Text(String),
    Bytes(Vec<u8>),
}

/// What one row turned out to be.
pub(crate) struct Outcome {
    /// The ID of the key that opened the value.
    pub(crate) opened: String,
    /// New column values when the row is not yet under the current key.
    pub(crate) update: Option<Vec<(&'static str, Set)>>,
}

/// One sealed column that `hoot rekey` rewrites.
pub(crate) struct Spec {
    /// Name in the report, `table` or `table.column`.
    pub(crate) name: &'static str,
    pub(crate) table: &'static str,
    /// Rows of this installation that hold a value. `$1` is the Slack team
    /// and `$2` the installation generation. The table alias is `t`.
    pub(crate) filter: &'static str,
    /// Columns the reseal function reads.
    pub(crate) columns: &'static str,
    pub(crate) reseal: fn(&Config, &PgRow) -> Result<Outcome>,
}

/// A table whose rows record a key ID and expire soon. They are counted, not
/// rewritten: they keep opening while their key stays configured.
struct Expiring {
    table: &'static str,
    key_id: &'static str,
    /// Live rows of this installation. Same parameters as [`Spec::filter`].
    filter: &'static str,
    lifetime: &'static str,
}

const EXPIRING: &[Expiring] = &[
    Expiring {
        table: "sandbox_results",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.generation=$2 AND t.expires_at>clock_timestamp()",
        lifetime: "30 minutes",
    },
    Expiring {
        table: "pr_reviews",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.generation=$2 AND t.expires_at>clock_timestamp()",
        lifetime: "10 minutes",
    },
    Expiring {
        table: "plugin_setup_candidates",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.expires_at>clock_timestamp()",
        lifetime: "minutes",
    },
    Expiring {
        table: "native_mcp_oauth_pending",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.generation=$2 AND t.expires_at>clock_timestamp()",
        lifetime: "10 minutes",
    },
    Expiring {
        table: "native_mcp_oauth_grants",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.generation=$2 AND t.expires_at>clock_timestamp()",
        lifetime: "1 hour",
    },
    Expiring {
        table: "personal_plugin_oauth_pending",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.workspace_generation=$2 AND t.expires_at>clock_timestamp()",
        lifetime: "minutes",
    },
    Expiring {
        table: "plugin_oauth_state",
        key_id: "verifier_key_id",
        filter: "t.team_id=$1 AND t.generation=$2 AND t.verifier_key_id IS NOT NULL AND t.expires_at>clock_timestamp()",
        lifetime: "10 minutes",
    },
    Expiring {
        table: "visual_artifacts",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.generation=$2 AND t.expires_at>clock_timestamp()",
        lifetime: "1 day",
    },
    Expiring {
        table: "run_files",
        key_id: "key_id",
        filter: "t.team_id=$1 AND t.generation=$2 AND t.expires_at>clock_timestamp()",
        lifetime: "1 day",
    },
];

/// Values that carry no key ID and expire with their question. They cannot be
/// counted without their binding, so the report only names them.
const UNCOUNTED: &str = "queue_runs (pending approvals, pauses and sign-in prompts), queue_plans, \
mcp_context and handoff_destinations drafts";

/// Tables whose rows record a key ID, for the unknown-key check.
fn labelled() -> Vec<(&'static str, &'static str, &'static str)> {
    let mut all: Vec<_> = EXPIRING
        .iter()
        .map(|e| (e.table, e.key_id, e.filter))
        .collect();
    all.extend([
        ("connection_credentials", "key_id", "t.team_id=$1"),
        ("plugin_credentials", "key_id", "t.team_id=$1"),
        ("plugin_grants", "key_id", "t.team_id=$1"),
        (
            "plugin_oauth_clients",
            "key_id",
            "t.team_id=$1 AND t.generation=$2 AND t.key_id IS NOT NULL",
        ),
        (
            "native_mcp_connections",
            "key_id",
            "t.team_id=$1 AND t.generation=$2 AND t.key_id IS NOT NULL",
        ),
        (
            "personal_plugin_grants",
            "key_id",
            "t.team_id=$1 AND t.workspace_generation=$2 AND t.key_id IS NOT NULL",
        ),
        (
            "mcp_skill_snapshots",
            "key_id",
            "t.team_id=$1 AND t.generation=$2 AND (t.approved_at IS NOT NULL OR t.expires_at>clock_timestamp())",
        ),
        (
            "custom_skills",
            "key_id",
            "t.team_id=$1 AND t.generation=$2",
        ),
        (
            "mcp_tool_catalog_approvals",
            "key_id",
            "t.team_id=$1 AND t.generation=$2",
        ),
        (
            "native_mcp_catalog_approvals",
            "key_id",
            "t.team_id=$1 AND t.generation=$2",
        ),
        (
            "paws_webhook_bindings",
            "key_id",
            "t.team_id=$1 AND t.generation=$2 AND (t.expires_at IS NULL OR t.expires_at>clock_timestamp())",
        ),
        (
            "github_webhook_settings",
            "key_id",
            "t.team_id=$1 AND t.generation=$2",
        ),
    ]);
    all
}

/// Reseal a `nonce || ciphertext` column whose row records its key ID.
pub(crate) fn visual(
    config: &Config,
    row: &PgRow,
    column: &'static str,
    id: Uuid,
    field: &str,
) -> Result<Outcome> {
    let key_id: String = row.try_get("key_id")?;
    let sealed: Vec<u8> = row.try_get(column)?;
    let plain = zeroize::Zeroizing::new(crate::visuals::open(config, &key_id, id, field, &sealed)?);
    let update = if key_id == config.key_id {
        None
    } else {
        Some(vec![
            ("key_id", Set::Text(config.key_id.clone())),
            (
                column,
                Set::Bytes(crate::visuals::seal(config, id, field, &plain)?),
            ),
        ])
    };
    Ok(Outcome {
        opened: key_id,
        update,
    })
}

/// Reseal a `nonce || ciphertext` column whose row records no key ID.
fn unlabelled(
    config: &Config,
    row: &PgRow,
    column: &'static str,
    id: Uuid,
    field: &str,
) -> Result<Outcome> {
    let sealed: Vec<u8> = row.try_get(column)?;
    let (opened, plain) = crate::visuals::open_unlabelled_with(config, id, field, &sealed)?;
    let plain = zeroize::Zeroizing::new(plain);
    let update = if opened == config.key_id {
        None
    } else {
        Some(vec![(
            column,
            Set::Bytes(crate::visuals::seal(config, id, field, &plain)?),
        )])
    };
    Ok(Outcome {
        opened: opened.to_owned(),
        update,
    })
}

fn specs() -> Vec<Spec> {
    let mut all = crate::settings::rekey::specs();
    all.extend([
        Spec {
            name: "mcp_skill_snapshots",
            table: "mcp_skill_snapshots",
            filter: "t.team_id=$1 AND t.generation=$2 AND t.markdown IS NOT NULL \
                     AND (t.approved_at IS NOT NULL OR t.expires_at>clock_timestamp())",
            columns: "t.id,t.key_id,t.markdown",
            reseal: |config, row| {
                let field = crate::mcp_skill_store::PURPOSE;
                visual(config, row, "markdown", row.try_get("id")?, field)
            },
        },
        Spec {
            name: "custom_skills",
            table: "custom_skills",
            filter: "t.team_id=$1 AND t.generation=$2",
            columns: "t.id,t.key_id,t.sealed_body",
            reseal: |config, row| {
                let field = crate::custom_skills::PURPOSE;
                visual(config, row, "sealed_body", row.try_get("id")?, field)
            },
        },
        Spec {
            name: "paws_webhook_bindings",
            table: "paws_webhook_bindings",
            filter: "t.team_id=$1 AND t.generation=$2 \
                     AND (t.expires_at IS NULL OR t.expires_at>clock_timestamp())",
            columns: "t.id,t.key_id,t.sealed_signer,t.origin,t.plugin_revision",
            reseal: |config, row| {
                let field = crate::paws_webhooks::setup::purpose(
                    row.try_get("origin")?,
                    row.try_get("plugin_revision")?,
                );
                visual(config, row, "sealed_signer", row.try_get("id")?, &field)
            },
        },
        Spec {
            name: "github_webhook_settings",
            table: "github_webhook_settings",
            filter: "t.team_id=$1 AND t.generation=$2",
            columns: "t.id,t.key_id,t.sealed_secret",
            reseal: |config, row| {
                let field = crate::github_webhooks::SECRET_PURPOSE;
                visual(config, row, "sealed_secret", row.try_get("id")?, field)
            },
        },
        Spec {
            name: "channel_settings.channel_instructions",
            table: "channel_settings",
            filter: "t.team_id=$1 AND t.generation=$2 AND t.channel_instructions IS NOT NULL",
            columns: "t.channel,t.channel_instructions",
            reseal: |config, row| {
                let channel: &str = row.try_get("channel")?;
                let (id, field) = crate::channels::guidance_binding(config, Some(channel));
                unlabelled(config, row, "channel_instructions", id, field)
            },
        },
        Spec {
            name: "workspace.workspace_instructions",
            table: "workspace",
            filter: "t.team_id=$1 AND t.generation=$2 AND t.workspace_instructions IS NOT NULL",
            columns: "t.workspace_instructions",
            reseal: |config, row| {
                let (id, field) = crate::channels::guidance_binding(config, None);
                unlabelled(config, row, "workspace_instructions", id, field)
            },
        },
        Spec {
            name: "memory_documents",
            table: "memory_documents",
            filter: "t.team_id=$1 AND t.generation=$2",
            columns: "t.scope_key,t.revision,t.sealed_markdown",
            reseal: |config, row| {
                let scope: &[u8] = row.try_get("scope_key")?;
                let revision: i64 = row.try_get("revision")?;
                let sealed: &[u8] = row.try_get("sealed_markdown")?;
                let (opened, plain) = crate::notes::open_document(config, scope, revision, sealed)
                    .map_err(|_| anyhow::anyhow!("memory document does not open"))?;
                let update = if opened == config.key_id {
                    None
                } else {
                    let sealed = crate::notes::seal_document(config, scope, revision, &plain)
                        .map_err(|_| anyhow::anyhow!("memory document does not seal"))?;
                    Some(vec![("sealed_markdown", Set::Bytes(sealed))])
                };
                Ok(Outcome {
                    opened: opened.to_owned(),
                    update,
                })
            },
        },
    ]);
    all.extend(crate::queue::history::rekey::specs());
    all
}

/// Counts for one sealed column.
pub struct Table {
    pub name: &'static str,
    /// Rows by the ID of the key that opens them, after this run.
    pub keys: BTreeMap<String, u64>,
    /// Rows this run moved to the current key.
    pub resealed: u64,
    /// Rows no configured key can open.
    pub unreadable: u64,
    /// `None` for a table that is rewritten, otherwise how long its rows live.
    pub expires_within: Option<&'static str>,
}

pub struct Report {
    pub current: String,
    pub previous: Vec<String>,
    pub dry_run: bool,
    pub tables: Vec<Table>,
}

impl Report {
    pub fn unreadable(&self) -> u64 {
        self.tables.iter().map(|t| t.unreadable).sum()
    }

    /// Rows still under a key other than the current one, by key ID.
    /// `rewritten` selects the tables `hoot rekey` rewrites or the expiring ones.
    pub fn on_older_keys(&self, rewritten: bool) -> BTreeMap<String, u64> {
        let mut all = BTreeMap::new();
        for table in self
            .tables
            .iter()
            .filter(|t| t.expires_within.is_none() == rewritten)
        {
            for (id, rows) in &table.keys {
                if *id != self.current && id != UNREADABLE {
                    *all.entry(id.clone()).or_default() += rows;
                }
            }
        }
        all
    }
}

fn counts(keys: &BTreeMap<String, u64>, current: &str) -> (u64, String) {
    let on_current = keys.get(current).copied().unwrap_or(0);
    let others: Vec<_> = keys
        .iter()
        .filter(|(id, _)| id.as_str() != current && id.as_str() != UNREADABLE)
        .map(|(id, rows)| format!("{}={rows}", crate::keyring::label(id)))
        .collect();
    let others = if others.is_empty() {
        "-".to_owned()
    } else {
        others.join(" ")
    };
    (on_current, others)
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let previous = if self.previous.is_empty() {
            "none".to_owned()
        } else {
            self.previous.join(", ")
        };
        writeln!(
            f,
            "Encryption keys: current {}, previous {previous}",
            self.current
        )?;
        if self.dry_run {
            writeln!(f, "Dry run: nothing was changed.")?;
        }
        writeln!(f)?;
        writeln!(
            f,
            "{:<40} {:>8} {:>9} {:>10}  older keys",
            "rewritten by hoot rekey", "current", "resealed", "unreadable"
        )?;
        for t in self.tables.iter().filter(|t| t.expires_within.is_none()) {
            let (current, others) = counts(&t.keys, &self.current);
            writeln!(
                f,
                "{:<40} {:>8} {:>9} {:>10}  {others}",
                t.name, current, t.resealed, t.unreadable
            )?;
        }
        writeln!(f)?;
        writeln!(
            f,
            "{:<40} {:>8} {:>9}  older keys",
            "left to expire", "current", "within"
        )?;
        for t in self.tables.iter().filter(|t| t.expires_within.is_some()) {
            let (current, others) = counts(&t.keys, &self.current);
            writeln!(
                f,
                "{:<40} {:>8} {:>9}  {others}",
                t.name,
                current,
                t.expires_within.unwrap_or_default()
            )?;
        }
        writeln!(
            f,
            "Not counted, expire within 1 day and open with any configured key: {UNCOUNTED}."
        )?;
        writeln!(f)?;
        let pending = self.on_older_keys(true);
        let expiring = self.on_older_keys(false);
        let list = |keys: &BTreeMap<String, u64>| {
            keys.iter()
                .map(|(id, rows)| format!("{}={rows}", crate::keyring::label(id)))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let unreadable = self.unreadable();
        if unreadable > 0 {
            writeln!(
                f,
                "Values that no configured key opens: {unreadable}. Do not remove a key before this is resolved."
            )?;
        }
        if pending.is_empty() {
            if unreadable == 0 {
                writeln!(f, "Rewritten tables: no rows remain on an older key.")?;
            }
        } else if self.dry_run {
            writeln!(
                f,
                "Rewritten tables: rows on older keys: {}. Run hoot rekey to move them.",
                list(&pending)
            )?;
        } else {
            writeln!(
                f,
                "Rewritten tables: rows still on older keys: {}. They were in use; run hoot rekey again.",
                list(&pending)
            )?;
        }
        if !expiring.is_empty() {
            writeln!(
                f,
                "Expiring tables: rows on older keys: {}. Wait for them to expire before removing a key.",
                list(&expiring)
            )?;
        }
        Ok(())
    }
}

/// One pass over a table. With `write`, rows under an older key are resealed.
async fn pass(db: &PgPool, config: &Config, spec: &Spec, write: bool) -> Result<Table> {
    let mut table = Table {
        name: spec.name,
        keys: BTreeMap::new(),
        resealed: 0,
        unreadable: 0,
        expires_within: None,
    };
    // Pages follow the physical row address, which every table has. A row a
    // concurrent writer moves behind the cursor is found by the next run.
    let page = format!(
        "SELECT t.ctid::text FROM {} t WHERE t.ctid > $3::tid AND $2::bigint IS NOT NULL AND ({})
         ORDER BY t.ctid LIMIT {BATCH}",
        spec.table, spec.filter
    );
    let fetch = format!(
        "SELECT t.ctid::text AS rekey_ctid, {} FROM {} t
         WHERE t.ctid = ANY($3::text[]::tid[]) AND $2::bigint IS NOT NULL AND ({}) {}",
        spec.columns,
        spec.table,
        spec.filter,
        if write {
            "FOR UPDATE OF t SKIP LOCKED"
        } else {
            ""
        }
    );
    let mut cursor = "(0,0)".to_owned();
    loop {
        let ids: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(page.as_str()))
            .bind(&config.team_id)
            .bind(config.generation)
            .bind(&cursor)
            .fetch_all(db)
            .await
            .with_context(|| format!("cannot read {}", spec.table))?;
        let Some(last) = ids.last() else { break };
        cursor = last.clone();
        let mut tx = db.begin().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(fetch.as_str()))
            .bind(&config.team_id)
            .bind(config.generation)
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await
            .with_context(|| format!("cannot read {}", spec.table))?;
        for row in rows {
            let outcome = match (spec.reseal)(config, &row) {
                Ok(outcome) => outcome,
                Err(error) => {
                    // One line per table says why, without the value.
                    // Every run ends with a read-only pass, so log there.
                    if table.unreadable == 0 && !write {
                        let reason = if error.is::<crate::keyring::UnknownKey>() {
                            "key_not_configured"
                        } else if error.is::<sqlx::Error>() {
                            "row_not_decoded"
                        } else {
                            "not_opened"
                        };
                        tracing::warn!(
                            event = "rekey.unreadable",
                            outcome = "skipped",
                            table = spec.name,
                            reason,
                            "a stored value was left unchanged"
                        );
                    }
                    table.unreadable += 1;
                    *table.keys.entry(UNREADABLE.to_owned()).or_default() += 1;
                    continue;
                }
            };
            let Some(update) = outcome.update.filter(|_| write) else {
                *table.keys.entry(outcome.opened).or_default() += 1;
                continue;
            };
            let assignments: Vec<_> = update
                .iter()
                .enumerate()
                .map(|(i, (column, _))| format!("{column}=${}", i + 2))
                .collect();
            let sql = format!(
                "UPDATE {} SET {} WHERE ctid=$1::tid",
                spec.table,
                assignments.join(",")
            );
            let address: String = row.try_get("rekey_ctid")?;
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(address);
            for (_, value) in update {
                query = match value {
                    Set::Text(text) => query.bind(text),
                    Set::Bytes(bytes) => query.bind(bytes),
                };
            }
            let changed = query
                .execute(&mut *tx)
                .await
                .with_context(|| format!("cannot update {}", spec.table))?;
            anyhow::ensure!(
                changed.rows_affected() == 1,
                "a locked row in {} moved",
                spec.table
            );
            table.resealed += 1;
            *table.keys.entry(config.key_id.clone()).or_default() += 1;
        }
        tx.commit().await?;
    }
    Ok(table)
}

async fn by_key_id(
    db: &PgPool,
    config: &Config,
    table: &str,
    key_id: &str,
    filter: &str,
) -> Result<Vec<(String, i64)>, sqlx::Error> {
    let sql = format!(
        "SELECT t.{key_id}, count(*) FROM {table} t
         WHERE $2::bigint IS NOT NULL AND ({filter}) GROUP BY 1"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&config.team_id)
        .bind(config.generation)
        .fetch_all(db)
        .await
}

/// Reseal every long-lived value under the current key, or only count with
/// `dry_run`. The report always describes the database after the run.
pub async fn run(db: &PgPool, config: &Config, dry_run: bool) -> Result<Report> {
    let mut tables = Vec::new();
    for spec in specs() {
        let mut resealed = 0;
        if !dry_run {
            resealed = pass(db, config, &spec, true).await?.resealed;
        }
        // A second, read-only pass states what is there now, including rows
        // the first pass could not lock.
        let mut table = pass(db, config, &spec, false).await?;
        table.resealed = resealed;
        tables.push(table);
    }
    for e in EXPIRING {
        let keys = by_key_id(db, config, e.table, e.key_id, e.filter)
            .await
            .with_context(|| format!("cannot read {}", e.table))?;
        tables.push(Table {
            name: e.table,
            keys: keys
                .into_iter()
                .map(|(id, rows)| (id, rows as u64))
                .collect(),
            resealed: 0,
            unreadable: 0,
            expires_within: Some(e.lifetime),
        });
    }
    Ok(Report {
        current: crate::keyring::label(&config.key_id),
        previous: config
            .opening_keys()
            .skip(1)
            .map(|k| crate::keyring::label(k.id()))
            .collect(),
        dry_run,
        tables,
    })
}

/// Stored values this configuration cannot open: rows that record a key ID
/// outside the ring, and memory that does not open with the index key. Each
/// entry is a sentence for an operator. Used by `hoot check` and at startup.
pub async fn unusable(db: &PgPool, config: &Config) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for (table, key_id, filter) in labelled() {
        let keys = match by_key_id(db, config, table, key_id, filter).await {
            Ok(keys) => keys,
            // The runtime role reads some tables only through functions.
            // `hoot rekey --check` covers them as the migration role.
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("42501") => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot read {table}")),
        };
        for (id, rows) in keys {
            if config.opening_key(&id).is_err() {
                found.push(format!(
                    "{rows} rows in {table} are sealed with encryption key {}, which is not configured",
                    crate::keyring::label(&id)
                ));
            }
        }
    }
    // Memory records no key ID. One document is enough to notice a missing
    // or wrong index key, which would otherwise make all memory look empty.
    let sample: Option<(Vec<u8>, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT scope_key,revision,sealed_markdown FROM memory_documents
         WHERE team_id=$1 AND generation=$2 LIMIT 1",
    )
    .bind(&config.team_id)
    .bind(config.generation)
    .fetch_optional(db)
    .await
    .context("cannot read memory_documents")?;
    if let Some((scope, revision, sealed)) = sample
        && crate::notes::open_document(config, &scope, revision, &sealed).is_err()
    {
        found.push(format!(
            "stored memory does not open with the configured keys. Check {} and {}",
            crate::keyring::PREVIOUS,
            crate::keyring::INDEX
        ));
    }
    Ok(found)
}
