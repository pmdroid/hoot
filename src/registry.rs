//! Durable per-workspace installation authority. LISTEN is only a cache hint.
use crate::{App, archive, broker, plugins};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
};

pub(crate) mod dashboard;
pub(crate) mod npm;
mod release;
pub(crate) mod retired;
pub(crate) mod signature;
pub(crate) mod updates;
pub use updates::scheduler;
mod destination;
mod model_text;
mod snapshot;
mod upgrades;
pub use snapshot::listen;
pub(crate) use snapshot::{Cache, Portable, load};
type Tx<'a> = Transaction<'a, Postgres>;

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Paws archives before 1.8.0 create issues through member-linked Paws
/// accounts, which Hoot no longer supports. Refuse them by name so an old
/// release fails at install or startup instead of half working.
const RETIRED_PAWS: &str =
    "Paws archives before 1.8.0 are no longer supported. Install the Paws 1.8.0 archive.";

fn retired_paws(data: &Value) -> bool {
    let manifest = &data["manifest.json"];
    manifest["id"] == "paws"
        && manifest["access"]["plugins"][0]["credential"]["kind"] != "origin_only"
}

// Transitional built-ins have host-owned outputs and no portable access
// declaration. Only exact build artifacts can use this compatibility path.
static DEFAULTS: LazyLock<BTreeMap<String, Vec<u8>>> = LazyLock::new(|| {
    let tools: Value = serde_json::from_str(crate::agent::plugin::BUNDLED).unwrap();
    let setup: Value =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/setup.json"))).unwrap();
    let skills: Value =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/skills.json"))).unwrap();
    let mut defaults = BTreeMap::new();
    for &(id, source) in plugins::BUNDLES {
        let find =
            |v: &Value, key: &str| v.as_array().unwrap().iter().find(|p| p[key] == id).cloned();
        let provider = find(&tools["providers"], "id");
        let entry = find(&setup["plugins"], "id");
        let data = json!({
            "plugin.js":source,
            "manifest.json":{
                "id":id,
                "tools":{"providers":provider.into_iter().collect::<Vec<_>>(),"version":2},
                "setup":{"plugins":entry.into_iter().collect::<Vec<_>>(),"version":1},
                "skills":find(&skills["plugins"],"plugin")
            }
        });
        defaults.insert(id.to_owned(), serde_json::to_vec(&data).unwrap());
    }
    defaults
});

/// Test-only embedded payloads for the SDK fixture plugins, in the same shape
/// as [`DEFAULTS`]. They are never seeded; a test installs one explicitly when
/// it needs a fixture plugin that the registry snapshot can load.
#[cfg(test)]
static FIXTURE_DEFAULTS: LazyLock<BTreeMap<String, Vec<u8>>> = LazyLock::new(|| {
    let tools: Value = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/tool-fixtures.json"
    )))
    .unwrap();
    plugins::FIXTURE_BUNDLES
        .iter()
        .filter_map(|&(id, source)| {
            let provider = tools["providers"]
                .as_array()?
                .iter()
                .find(|p| p["id"] == id)?
                .clone();
            let read = provider["tools"]
                .as_array()?
                .iter()
                .find(|t| t["access"] == "read")?["name"]
                .as_str()?
                .to_owned();
            let skills = crate::agent::plugin::skills::fixture_bundle(
                &provider,
                &read,
                "Read before drafting a change.\n",
            );
            let data = json!({
                "plugin.js":source,
                "manifest.json":{
                    "id":id,
                    "tools":{"providers":[provider],"version":2},
                    "setup":{"plugins":[],"version":1},
                    "skills":skills
                }
            });
            Some((id.to_owned(), serde_json::to_vec(&data).unwrap()))
        })
        .collect()
});

/// The embedded payload a test installs for an SDK fixture plugin.
#[cfg(test)]
pub(crate) fn fixture_payload(id: &str) -> Option<Vec<u8>> {
    FIXTURE_DEFAULTS.get(id).cloned()
}

fn embedded(id: &str) -> Option<&'static Vec<u8>> {
    let found = DEFAULTS.get(id);
    #[cfg(test)]
    let found = found.or_else(|| FIXTURE_DEFAULTS.get(id));
    found
}

/// An embedded release of a bundle this build no longer ships. Hoot keeps
/// its rows untouched and loads nothing from it.
fn retired(v: &Version) -> bool {
    v.source == "embedded" && !ships(&v.plugin_id)
}

/// Whether this build embeds a bundle with this identity.
fn ships(id: &str) -> bool {
    embedded(id).is_some()
}

fn reserved(id: &str) -> bool {
    static AUTH: LazyLock<Vec<Value>> = LazyLock::new(|| {
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/auth.json"))).unwrap()
    });
    matches!(id, "slack" | "openrouter" | "hoot")
        || DEFAULTS.contains_key(id)
        || retired::listed(id)
        || AUTH.iter().any(|form| form["id"] == id)
        || DEFAULTS.values().any(|bytes| {
            let data: Value = serde_json::from_slice(bytes).unwrap();
            data["manifest.json"]["setup"]["plugins"][0]["auth"]
                .as_array()
                .is_some_and(|choices| choices.iter().any(|c| c["id"] == id))
        })
}

pub(crate) async fn disabled(app: &App, id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM plugin_installations WHERE team_id=$1 AND plugin_id=$2 AND state<>'enabled')")
        .bind(&app.config.team_id).bind(id).fetch_one(&app.db).await?)
}

#[derive(sqlx::FromRow)]
struct Version {
    plugin_id: String,
    digest: String,
    payload: Vec<u8>,
    publisher: String,
    release: String,
    source: String,
    reviewed: bool,
    approval: Value,
}
impl Version {
    fn validate(&self) -> Result<Value> {
        ensure!(self.digest == hash(&self.payload), "bad plugin digest");
        if self.source == "embedded" {
            ensure!(
                embedded(&self.plugin_id) == Some(&self.payload),
                "incompatible embedded version"
            );
        } else {
            archive::decode(&self.payload)?;
        }
        let v: Value = serde_json::from_slice(&self.payload)?;
        ensure!(
            v["manifest.json"]["id"] == self.plugin_id,
            "plugin identity mismatch"
        );
        Ok(v)
    }
    /// The signature the host verified when it admitted this version. The
    /// record is kept beside the access approval of the immutable version.
    fn signature(&self) -> Option<signature::Record> {
        signature::Record::from_value(self.approval.get(signature::KEY)?)
    }
    /// The reviewed access approval without the signature record.
    fn access_approval(&self) -> Value {
        let mut approval = self.approval.clone();
        if let Some(fields) = approval.as_object_mut() {
            fields.remove(signature::KEY);
        }
        approval
    }
    async fn save(&self, tx: &mut Tx<'_>, team: &str) -> Result<()> {
        sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(team).bind(&self.plugin_id).bind(&self.digest).bind(&self.payload).bind(&self.publisher).bind(&self.release).bind(&self.source).bind(self.reviewed).bind(&self.approval).execute(&mut **tx).await?;
        Ok(())
    }
}

pub(crate) async fn seed(app: &App, tx: &mut Tx<'_>) -> Result<()> {
    let team = &app.config.team_id;
    // Both hashes cover the plugin identity, planner, tools, setup and skills.
    // Never auto-upgrade an archive or an unreviewed pair of builds.
    let upgrades = upgrades::reviewed()?;
    retired::reconcile(tx, team).await?;
    for (id, payload) in DEFAULTS.iter() {
        let installed: Option<(String, i64, String, bool)> = sqlx::query_as(
            "SELECT i.digest,i.revision,i.state,v.source='embedded' AND v.reviewed AND v.publisher='embedded'
             FROM plugin_installations i JOIN plugin_versions v USING(team_id,plugin_id,digest)
             WHERE i.team_id=$1 AND i.plugin_id=$2 FOR UPDATE OF i",
        )
        .bind(team)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        let digest = hash(payload);
        let (revision, state, action) = match installed {
            None => (1, "enabled".to_owned(), "seed"),
            Some((previous, revision, state, true)) if previous != digest => {
                if !upgrades
                    .get(id)
                    .is_some_and(|policy| policy.allows(&previous, &digest))
                {
                    ensure!(
                        state != "enabled",
                        "unapproved embedded upgrade for {id} from {previous} to {digest}. Check the build and src/registry/upgrades.json. This binary bundled its plugins with Bun {}; reviewed digests come from Bun {}",
                        env!("HOOT_BUILD_BUN"),
                        env!("HOOT_PINNED_BUN")
                    );
                    continue;
                }
                (
                    revision.checked_add(1).context("revision overflow")?,
                    state,
                    "upgrade",
                )
            }
            _ => continue,
        };
        let v = Version {
            plugin_id: id.clone(),
            release: digest.clone(),
            digest,
            payload: payload.clone(),
            publisher: "embedded".into(),
            source: "embedded".into(),
            reviewed: true,
            approval: Value::Null,
        };
        v.save(tx, team).await?;
        record(
            tx,
            team,
            &v,
            Change {
                revision,
                epoch: revision,
                state: &state,
                action,
                actor: "system",
                reviewed: true,
            },
        )
        .await?;
        // Old jobs must never execute under a replacement planner.
        if revision != 1 {
            continue;
        }
        sqlx::query("INSERT INTO plugin_pins SELECT id,team_id,$2,$3,1,1 FROM queue_runs WHERE team_id=$1 AND grants @> jsonb_build_array(jsonb_build_object('plugin',$2::text)) ON CONFLICT DO NOTHING")
        .bind(team).bind(id).bind(&v.digest).execute(&mut **tx).await?;
    }
    snapshot::validate(tx, team).await
}

struct Change<'a> {
    revision: i64,
    epoch: i64,
    state: &'a str,
    action: &'a str,
    actor: &'a str,
    reviewed: bool,
}

async fn record(tx: &mut Tx<'_>, team: &str, v: &Version, c: Change<'_>) -> Result<()> {
    sqlx::query("INSERT INTO plugin_installations(team_id,plugin_id,digest,revision,epoch,state) VALUES($1,$2,$3,$4,$5,$6)
      ON CONFLICT(team_id,plugin_id) DO UPDATE SET digest=excluded.digest,revision=excluded.revision,epoch=excluded.epoch,state=excluded.state")
    .bind(team).bind(&v.plugin_id).bind(&v.digest).bind(c.revision).bind(c.epoch).bind(c.state).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO plugin_history(team_id,plugin_id,revision,digest,actor,action,reviewed) VALUES($1,$2,$3,$4,$5,$6,$7)")
    .bind(team).bind(&v.plugin_id).bind(c.revision).bind(&v.digest).bind(c.actor).bind(c.action).bind(c.reviewed).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM plugin_oauth_state WHERE team_id=$1 AND plugin_id=$2")
        .bind(team)
        .bind(&v.plugin_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM plugin_setup_candidates WHERE team_id=$1 AND plugin_id=$2")
        .bind(team)
        .bind(&v.plugin_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("SELECT pg_notify('hoot_plugins',$1)")
        .bind(json!([team, v.plugin_id, c.revision]).to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

// Previous effective releases are retained, but their authority must never
// address a different origin. The workspace and review transaction lock the
// install decision before this reset and the new revision commit together.
/// Saved credentials stay bound to the destination they were entered for, so
/// a connected app must be disconnected before its destination changes.
#[derive(Debug)]
pub(crate) struct DestinationConnected;

impl std::fmt::Display for DestinationConnected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("disconnect before changing the plugin destination")
    }
}

impl std::error::Error for DestinationConnected {}

async fn reset_destination_connection(tx: &mut Tx<'_>, team: &str, plugin: &str) -> Result<()> {
    for sql in [
        "DELETE FROM plugin_credentials WHERE team_id=$1 AND plugin_id IN ($2, $2 || ':settings')",
        "DELETE FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2",
        "DELETE FROM plugin_grants WHERE team_id=$1 AND plugin_id=$2",
        "DELETE FROM plugin_oauth_clients WHERE team_id=$1 AND plugin_id=$2",
        "DELETE FROM connection_credentials WHERE team_id=$1 AND provider=$2",
    ] {
        sqlx::query(sql)
            .bind(team)
            .bind(plugin)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    plugin: String,
    expected: i64,
    action: String,
    actor: String,
    file: Option<std::path::PathBuf>,
    /// Detached `plugin.hoot.sig` for `file`.
    signature: Option<std::path::PathBuf>,
    publisher: Option<String>,
    target: Option<String>,
    reviewed_digest: Option<String>,
    #[serde(default)]
    approval: Value,
}

fn permissions(v: &Value) -> Value {
    let m = &v["manifest.json"];
    let tools = m["tools"]["providers"][0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| json!([t["name"], t["operation"], t["capabilities"], t["access"]]))
        .collect::<Vec<_>>();
    json!([m["access"], tools, m["setup"]["plugins"][0]["auth"]])
}

/// Local operator interface. The digest pin comes from independent review,
/// never from a field in the archive or from a dashboard upload.
pub async fn apply(app: &App, input: &str) -> Result<i64> {
    let r: Request = serde_json::from_str(input)?;
    ensure!(
        !r.actor.trim().is_empty() && r.actor.len() <= 128,
        "missing actor"
    );
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR UPDATE")
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_one(&mut *tx)
        .await?;
    let done = change(app, tx, r, None).await?;
    Ok(done.revision)
}

/// An archive that already passed dashboard staging.
struct Upload {
    payload: Vec<u8>,
    /// The signature staging verified for the uploaded bytes, if any.
    signature: Option<signature::Record>,
}

/// The result of a committed change.
struct Committed {
    revision: i64,
    /// The verified signature of the version that is now current.
    signature: Option<signature::Record>,
}

/// Once any release of a plugin was admitted with a verified signature, a
/// later archive for the same plugin must be signed as well.
async fn signed_before(db: &mut sqlx::PgConnection, team: &str, plugin: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM plugin_versions WHERE team_id=$1 AND plugin_id=$2
         AND jsonb_typeof(approval->'signature')='object')",
    )
    .bind(team)
    .bind(plugin)
    .fetch_one(db)
    .await?)
}

async fn change(
    app: &App,
    mut tx: Tx<'_>,
    r: Request,
    upload: Option<Upload>,
) -> Result<Committed> {
    let team = app.config.team_id.as_str();
    let id = &r.plugin;
    let old:Option<(i64,i64,String,String)>=sqlx::query_as("SELECT revision,epoch,state,digest FROM plugin_installations WHERE team_id=$1 AND plugin_id=$2")
    .bind(team).bind(id).fetch_optional(&mut *tx).await?;
    let (rev, epoch, state, current) = old.unwrap_or_default();
    ensure!(rev == r.expected, "stale plugin revision");
    let get = "SELECT * FROM plugin_versions WHERE team_id=$1 AND plugin_id=$2 AND digest=$3";
    let previous = sqlx::query_as::<_, Version>(get)
        .bind(team)
        .bind(id)
        .bind(&current)
        .fetch_optional(&mut *tx)
        .await?;
    let installing = r.action == "install";
    let (version, next) = match r.action.as_str() {
        "install" | "update" => {
            ensure!(
                installing == (rev == 0 || state == "removed"),
                "invalid installation state"
            );
            let (payload, staged, detached) = match upload {
                Some(upload) => (upload.payload, upload.signature, None),
                None => (
                    archive::read(
                        r.file.as_deref().context("missing archive")?,
                        archive::LIMIT,
                    )?,
                    None,
                    r.signature
                        .as_deref()
                        .map(|path| archive::read(path, archive::SIGNATURE_LEN))
                        .transpose()?,
                ),
            };
            let digest = hash(&payload);
            let reviewed = r.reviewed_digest.as_ref() == Some(&digest);
            ensure!(
                reviewed || (installing && r.reviewed_digest.is_none()),
                "reviewed digest required"
            );
            archive::decode(&payload)?;
            let value: Value = serde_json::from_slice(&payload)?;
            let publisher = r.publisher.context("missing publisher")?;
            ensure!(
                !publisher.trim().is_empty() && publisher != "embedded" && !reserved(id),
                "reserved identity"
            );
            // Accept or refuse the archive by its signature before it is
            // stored. Only the host writes the record into the approval.
            let proof = match (&staged, &detached) {
                (Some(record), _) => Some(signature::Proof::Staged(record)),
                (None, Some(bytes)) => Some(signature::Proof::Detached(bytes)),
                (None, None) => None,
            };
            let signed_before = signed_before(&mut tx, team, id).await?;
            let record = app
                .config
                .plugin_signatures
                .admit(&publisher, &payload, proof, signed_before)
                .inspect_err(|reason| reason.log(id))?;
            let mut approval = r.approval;
            ensure!(
                approval.get(signature::KEY).is_none(),
                "the approval cannot carry a signature"
            );
            if let Some(record) = &record {
                if !approval.is_object() {
                    approval = json!({});
                }
                approval[signature::KEY] = record.to_value();
            }
            let v = Version {
                plugin_id: id.clone(),
                digest,
                payload,
                publisher,
                release: value["manifest.json"]["version"].as_str().unwrap().into(),
                source: "archive".into(),
                reviewed,
                approval,
            };
            v.validate()?;
            v.save(&mut tx, team).await?;
            (
                v,
                if reviewed && (installing || state == "enabled") {
                    "enabled"
                } else {
                    "disabled"
                },
            )
        }
        "restore" | "rollback" | "enable" | "disable" | "remove" => {
            ensure!(rev > 0, "unknown plugin");
            let (digest, next) = match r.action.as_str() {
                "restore" if state == "removed" && r.reviewed_digest.is_some() => {
                    (r.target.as_ref().context("missing target")?, "enabled")
                }
                "rollback" if state != "removed" => (
                    r.target.as_ref().context("missing rollback digest")?,
                    state.as_str(),
                ),
                "enable" if state != "enabled" => (&current, "enabled"),
                "disable" if state == "enabled" => (&current, "disabled"),
                "remove" if state != "removed" => (&current, "removed"),
                _ => anyhow::bail!("invalid transition"),
            };
            (
                sqlx::query_as::<_, Version>(get)
                    .bind(team)
                    .bind(id)
                    .bind(digest)
                    .fetch_one(&mut *tx)
                    .await?,
                next,
            )
        }
        _ => anyhow::bail!("unknown action"),
    };
    let reviewed = r.reviewed_digest.as_ref() == Some(&version.digest);
    let mut compatible = false;
    if !matches!(r.action.as_str(), "disable" | "remove") {
        let data = version.validate()?;
        if let Some(old) = previous {
            let before = old.validate()?;
            let credential = |v: &Value| {
                v["manifest.json"]["access"]["plugins"][0]["credential"]["kind"] == "origin_only"
            };
            if old.source == "archive" && !credential(&before) && credential(&data) {
                ensure!(reviewed, "review the notification-only replacement");
                // Drop obsolete action authority before admitting the new
                // origin-only release, even if the server did not change.
                for sql in [
                    "DELETE FROM plugin_credentials WHERE team_id=$1 AND plugin_id IN ($2,$2 || ':settings')",
                    "DELETE FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2",
                    "DELETE FROM plugin_grants WHERE team_id=$1 AND plugin_id=$2",
                    "DELETE FROM plugin_oauth_clients WHERE team_id=$1 AND plugin_id=$2",
                ] {
                    sqlx::query(sql)
                        .bind(team)
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            if old.source == "archive" && destination::origin(&before) != destination::origin(&data)
            {
                ensure!(reviewed, "review the new plugin destination");
                if state != "removed" {
                    let connected: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT FROM plugin_credentials
                         WHERE team_id=$1 AND plugin_id IN ($2, $2 || ':settings'))
                         OR EXISTS(SELECT FROM plugin_grants WHERE team_id=$1 AND plugin_id=$2)
                         OR EXISTS(SELECT FROM connection_credentials WHERE team_id=$1 AND provider=$2)",
                    )
                    .bind(team)
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
                    if connected {
                        return Err(DestinationConnected.into());
                    }
                }
                reset_destination_connection(&mut tx, team, id).await?;
            }
            compatible =
                old.publisher == version.publisher && permissions(&before) == permissions(&data);
            ensure!(
                compatible || reviewed,
                "publisher or permissions require explicit review"
            );
            if before["manifest.json"]["setup"] != data["manifest.json"]["setup"] {
                let saved: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2)",
                )
                .bind(team)
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
                for field in ["auth", "sections"] {
                    ensure!(
                        !saved
                            || before["manifest.json"]["setup"]["plugins"][0][field]
                                == data["manifest.json"]["setup"]["plugins"][0][field],
                        "incompatible saved settings"
                    );
                }
            }
        }
        if version.reviewed {
            ensure!(
                !destination::unresolved(&data),
                "configure the plugin destination first"
            );
            snapshot::check(&version, &data).await?;
        }
    }
    ensure!(next != "enabled" || version.reviewed, "untrusted release");
    let epoch = if compatible && next == "enabled" && state == "enabled" {
        epoch
    } else {
        rev + 1
    };
    if version.source != "embedded" && (!compatible || state == "removed") {
        sqlx::query("UPDATE channel_grants SET approved=false WHERE team_id=$1 AND plugin_id=$2 AND origin='plugin' AND approved")
            .bind(team).bind(id).execute(&mut *tx).await?;
    }
    record(
        &mut tx,
        team,
        &version,
        Change {
            revision: rev + 1,
            epoch,
            state: next,
            action: &r.action,
            actor: &r.actor,
            reviewed,
        },
    )
    .await?;
    snapshot::validate(&mut tx, team).await?;
    tx.commit().await?;
    let signature = version.signature();
    if matches!(r.action.as_str(), "install" | "update") {
        // An unsigned archive is allowed only without configured keys. Say so
        // plainly wherever the result is recorded.
        match &signature {
            Some(_) => tracing::info!(
                event = "plugins.signature",
                outcome = "verified",
                plugin = %id,
                operation = %r.action,
                revision = rev + 1,
                "Installed a plugin archive with a verified signature"
            ),
            None => tracing::warn!(
                event = "plugins.signature",
                outcome = "unsigned",
                plugin = %id,
                operation = %r.action,
                revision = rev + 1,
                "Installed an unsigned plugin archive"
            ),
        }
    }
    Ok(Committed {
        revision: rev + 1,
        signature,
    })
}

pub(crate) struct Dispatch {
    pub id: String,
    pub plugin: Arc<Portable>,
    app: App,
    run: Option<(crate::Job, crate::Access)>,
}

impl Portable {
    pub(crate) fn broker(
        self: &Arc<Self>,
        app: &App,
        id: &str,
        run: Option<(&crate::Job, crate::Access)>,
    ) -> broker::Broker {
        let mut b = broker::Broker::new(
            self.access.clone(),
            Arc::new(crate::settings::grants::PgStore(app.clone())),
            app.egress.clone(),
        );
        b.runtime = Some(Dispatch {
            id: id.into(),
            plugin: self.clone(),
            app: app.clone(),
            run: run.map(|(j, a)| (j.clone(), a)),
        });
        b
    }
}

impl Dispatch {
    pub(crate) fn public_url(&self) -> &str {
        &self.app.config.public_url
    }

    pub async fn check(&self) -> Result<()> {
        if let Some((job, access)) = &self.run {
            let w = crate::queue::live_workspace(&self.app, job).await?;
            let request = crate::policy::Request::plugin(job, &self.id, *access);
            ensure!(
                crate::policy::allow(&self.app, &w, &request, &self.app.db).await?,
                "revoked"
            );
            sqlx::query("SELECT 1 FROM plugin_pins p JOIN plugin_installations i USING(team_id,plugin_id,epoch)
                WHERE p.team_id=$1 AND p.run_id=$2 AND p.plugin_id=$3 AND p.digest=$4 AND p.revision=$5 AND i.state='enabled'")
                .bind(&self.app.config.team_id).bind(job.id).bind(&self.id)
                .bind(&self.plugin.digest).bind(self.plugin.revision).fetch_one(&self.app.db).await?;
            if *access == crate::Access::Read {
                return Ok(());
            }
        }
        sqlx::query("SELECT 1 FROM plugin_installations i JOIN workspace w USING(team_id) WHERE team_id=$1 AND w.generation=$2 AND plugin_id=$3 AND i.revision=$4 AND state='enabled'")
        .bind(&self.app.config.team_id).bind(self.app.config.generation).bind(&self.id).bind(self.plugin.revision).fetch_one(&self.app.db).await?;
        Ok(())
    }
}

/// An enabled Paws 1.7.0 installation as an older Hoot left it. The current
/// host refuses to install one, so upgrade tests write it directly.
#[cfg(test)]
pub(crate) async fn install_retired_paws_fixture(app: &App, origin: &str) -> Result<()> {
    let payload = destination::bind(
        include_bytes!("../tests/fixtures/paws-actions-1.7.0.hoot"),
        origin,
    )?;
    let data: Value = serde_json::from_slice(&payload)?;
    let v = Version {
        plugin_id: "paws".into(),
        digest: hash(&payload),
        publisher: "Local archive".into(),
        release: "1.7.0".into(),
        source: "archive".into(),
        reviewed: true,
        approval: dashboard::approval(&data["manifest.json"])?,
        payload,
    };
    let team = &app.config.team_id;
    let mut tx = app.db.begin().await?;
    v.save(&mut tx, team).await?;
    let change = Change {
        revision: 1,
        epoch: 1,
        state: "enabled",
        action: "install",
        actor: "fixture",
        reviewed: true,
    };
    record(&mut tx, team, &v, change).await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn skills(app: &App, job: &crate::Job, plugin: &str) -> Result<Value> {
    let w = crate::queue::live_workspace(app, job).await?;
    let grant = w
        .approved()
        .find(|g| g.plugin == plugin)
        .context("missing grant")?;
    let request = crate::policy::Request::plugin(job, plugin, grant.operation);
    ensure!(
        crate::policy::allow(app, &w, &request, &app.db).await?,
        "revoked"
    );
    let snapshot = load(app, Some(job)).await?;
    Ok(snapshot
        .skills
        .get(plugin)
        .context("no skill manifest")?
        .clone())
}
