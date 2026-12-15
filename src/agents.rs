//! Confirmed cloud agent runs. Each provider is a plugin:
//! `plugins/<id>/setup.ts` declares its Apps entry with the shared API key
//! form, the Slack channel picker, the target and an optional expiry,
//! `plugins/<id>/agent.ts` declares the reviewed [`Contract`] (API origin,
//! launch and status paths, web origin, side effects, target format and the
//! setup fields to bind) and `plugins/<id>/index.ts` shapes the launch body
//! and projects responses. This module has no provider-specific code.
//!
//! The settings host (PAS-3916) stores the key and values. Saving binds the
//! connection to its channel and target ([`bind`]), which derives `agents`
//! channel grants (PAS-3920). Rust holds the key, shows the exact request for
//! requester-only confirmation, rechecks live grants, admin access, the
//! settings revision and expiry, and persists every launch in PostgreSQL
//! before the paid request so no approval can start two tasks.
use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{Context as _, Result, ensure};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Access, App, Job, Workspace,
    agent::Failure,
    policy,
    providers::apps::Summary,
    settings::setup::{manifest::Entry, store::Store as _},
};

/// The connection every cloud agent setup uses until named connections land.
pub(crate) const SHARED: &str = "shared";
/// The grant capability of cloud agent tools. Only bindings derive it.
pub(crate) const CAPABILITY: &str = "agents";

/// Host-checked target formats a contract may name.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// `owner/name`, as GitHub accepts it.
    Repository,
    /// One identifier of letters, digits, `.`, `_` and `-`.
    Slug,
}

impl Target {
    pub fn check(self, value: &str) -> bool {
        match self {
            Self::Repository => repository(value),
            Self::Slug => {
                (1..=256).contains(&value.len())
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && value != "."
                    && value != ".."
            }
        }
    }
}

/// Setup field ids a contract binds.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bound {
    pub channel: String,
    pub target: String,
    pub expires: Option<String>,
}

/// The reviewed contract a plugin declares with `defineAgent`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    pub id: String,
    name: String,
    api: String,
    start: String,
    status: Vec<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    web: String,
    side_effects: String,
    target_format: Target,
    auth: String,
    fields: Bound,
}

/// Remote IDs of one task, keyed by the contract's placeholder names.
pub type RemoteIds = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u64,
    agents: Vec<Contract>,
    /// The fixture's Apps setup manifest, in `agent-fixtures.json` only.
    #[serde(default)]
    #[cfg_attr(not(test), allow(dead_code))]
    setup: Option<Value>,
}

fn manifest(json: &str) -> Manifest {
    let m: Manifest = serde_json::from_str(json).expect("invalid cloud agent contracts");
    assert_eq!(m.version, 1, "unsupported cloud agent contract version");
    m
}

/// A reviewed cloud agent provider, built from its plugin declarations.
#[derive(Debug)]
pub struct Spec {
    pub id: String,
    pub label: String,
    /// HTTPS origin of the provider API, without a trailing slash.
    pub api: String,
    /// Fixed path for the single launch request (POST).
    pub start: String,
    /// Fixed GET path templates read in order for a status update. Each
    /// `{name}` fills one whole segment with the remote ID of that name.
    pub status: Vec<String>,
    /// Placeholder names in first-use order. The first is the task ID people see.
    pub ids: Vec<String>,
    /// Fixed, non-secret headers sent with every request to the provider.
    pub headers: BTreeMap<String, String>,
    /// Links shown in Slack must start with this prefix.
    pub web: String,
    /// What a launch can change, shown in the confirmation.
    pub side_effects: String,
    pub target: Target,
    /// The `auth.apiKey` form id that holds the key.
    pub auth: String,
    pub(crate) fields: Bound,
    /// The reviewed planner bundle.
    pub bundle: &'static str,
    /// The trusted bundle ID used in planner diagnostics.
    plugin: &'static str,
}

fn path(value: &str) -> bool {
    value.starts_with('/')
        && value.len() <= 128
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~/-".contains(&b))
}

pub const MAX_STATUS_READS: usize = 3;
const MAX_IDS: usize = 4;

fn id_name(name: &str) -> bool {
    let mut b = name.bytes();
    name.len() <= 32
        && b.next().is_some_and(|c| c.is_ascii_lowercase())
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

/// Placeholder names of one status path template, if it is well formed:
/// literal segments as in [`path`], and `{name}` segments that fill a whole
/// segment, each name once.
fn template(value: &str) -> Option<Vec<String>> {
    let rest = value.strip_prefix('/').filter(|_| value.len() <= 160)?;
    let mut names = Vec::new();
    for segment in rest.split('/') {
        if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            if !id_name(name) || names.iter().any(|n| n == name) {
                return None;
            }
            names.push(name.to_owned());
        } else if segment.is_empty()
            || segment.len() > 64
            || segment == "."
            || segment == ".."
            || !segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
        {
            return None;
        }
    }
    (!names.is_empty()).then_some(names)
}

/// Header names the host owns, or that could carry credentials or reroute.
fn header_ok(name: &str, value: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let reserved = [
        "host",
        "transfer-encoding",
        "connection",
        "keep-alive",
        "te",
        "trailer",
        "upgrade",
        "expect",
        "idempotency-key",
        "forwarded",
        "via",
        "origin",
        "referer",
        "accept-encoding",
        "x-real-ip",
    ];
    let prefixes = [
        "content-",
        "x-forwarded-",
        "proxy-",
        "sec-",
        "x-http-method",
    ];
    let secret = [
        "auth",
        "key",
        "token",
        "secret",
        "session",
        "cookie",
        "signature",
        "password",
    ];
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !reserved.contains(&lower.as_str())
        && !prefixes.iter().any(|p| lower.starts_with(p))
        && !secret.iter().any(|s| lower.contains(s))
        && (1..=128).contains(&value.len())
        && value.bytes().all(|b| (0x20..0x7f).contains(&b))
        && value.trim() == value
}

/// The remote IDs a contract's status paths need, in first-use order.
fn placeholders(status: &[String]) -> Option<Vec<String>> {
    if status.is_empty() || status.len() > MAX_STATUS_READS {
        return None;
    }
    let mut ids: Vec<String> = Vec::new();
    for (i, path) in status.iter().enumerate() {
        if status[..i].contains(path) {
            return None;
        }
        for name in template(path)? {
            if !ids.contains(&name) {
                ids.push(name);
            }
        }
    }
    (ids.len() <= MAX_IDS).then_some(ids)
}

fn https_origin(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|u| {
        u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && u.origin().ascii_serialization() == value
    })
}

fn label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

impl Spec {
    /// Check a declared contract again on the host, which trusts no plugin.
    pub(crate) fn new(contract: Contract, plugin: crate::plugins::Bundle) -> Result<Self> {
        let bundle = plugin.source;
        let plugin = plugin.id;
        let Contract {
            id,
            name,
            api,
            start,
            status,
            headers,
            web,
            side_effects,
            target_format,
            auth,
            fields,
        } = contract;
        let names = [&fields.channel, &fields.target];
        let ids = placeholders(&status).unwrap_or_default();
        let mut lower: Vec<String> = headers.keys().map(|k| k.to_ascii_lowercase()).collect();
        lower.sort();
        lower.dedup();
        ensure!(
            https_origin(&api)
                && path(&start)
                && !start.ends_with('/')
                && !ids.is_empty()
                && headers.len() <= 4
                && lower.len() == headers.len()
                && headers.iter().all(|(k, v)| header_ok(k, v))
                && web.len() <= 256
                && url::Url::parse(&web).is_ok_and(|u| {
                    https_origin(&u.origin().ascii_serialization())
                        && web.starts_with(&format!("{}/", u.origin().ascii_serialization()))
                })
                && label(&name, 48)
                && label(&side_effects, 300)
                && fields.channel != fields.target
                && fields.expires.as_ref().is_none_or(|e| !names.contains(&e)),
            "invalid cloud agent contract for {id}"
        );
        Ok(Self {
            id,
            label: name,
            api,
            start,
            status,
            ids,
            headers,
            web,
            side_effects,
            target: target_format,
            auth,
            fields,
            bundle,
            plugin,
        })
    }

    /// The status read URLs for these remote IDs, which must be exactly the
    /// contract's placeholders. IDs fill whole segments, so they cannot
    /// change the path.
    pub fn status_paths(&self, ids: &RemoteIds) -> Option<Vec<String>> {
        if ids.len() != self.ids.len()
            || !self
                .ids
                .iter()
                .all(|n| ids.get(n).is_some_and(|v| task_id(v)))
        {
            return None;
        }
        Some(
            self.status
                .iter()
                .map(|t| {
                    t.split('/')
                        .map(|seg| {
                            seg.strip_prefix('{')
                                .and_then(|s| s.strip_suffix('}'))
                                .and_then(|n| ids.get(n))
                                .map_or(seg, String::as_str)
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .collect(),
        )
    }

    /// The task ID people see and the status tool takes.
    pub fn primary<'a>(&self, ids: &'a RemoteIds) -> Option<&'a str> {
        ids.get(&self.ids[0]).map(String::as_str)
    }

    /// The setup entry must still bind what the contract names: one API key
    /// choice, a required host channel picker and a required target.
    fn matches(&self, entry: &Entry) -> bool {
        use crate::settings::setup::manifest::{AuthKind, Kind};
        let always = |id: &str| {
            entry
                .field(id)
                .filter(|f| f.required && f.visible_when.is_none())
        };
        entry.auth.len() == 1
            && entry.auth[0].id == self.auth
            && entry.auth[0].kind == AuthKind::ApiKey
            && always(&self.fields.channel).is_some_and(|f| {
                matches!(&f.kind, Kind::DynamicSelect { host: true, multiple: false, source, .. }
                    if source == crate::settings::setup::manifest::SLACK_CHANNELS)
            })
            && always(&self.fields.target).is_some_and(|f| {
                matches!(
                    f.kind,
                    Kind::Text {
                        multiline: false,
                        ..
                    } | Kind::DynamicSelect {
                        multiple: false,
                        host: false,
                        ..
                    }
                )
            })
            && self.fields.expires.as_ref().is_none_or(|id| {
                entry.field(id).is_some_and(|f| {
                    matches!(f.kind, Kind::Text { .. }) && f.visible_when.is_none()
                })
            })
    }
}

/// Repository-style target `owner/name`, as GitHub accepts it.
pub fn repository(target: &str) -> bool {
    target.split_once('/').is_some_and(|(owner, name)| {
        crate::providers::github::owner(owner)
            && (1..=100).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && name != "."
            && name != ".."
    })
}

/// The reviewed bundle of `id`. SDK fixtures exist in test builds only.
fn bundle(id: &str) -> Option<crate::plugins::Bundle> {
    let find = |list: &[(&'static str, &'static str)]| {
        list.iter()
            .find(|(b, _)| *b == id)
            .map(|&(id, source)| crate::plugins::Bundle { id, source })
    };
    let found = find(crate::plugins::BUNDLES);
    #[cfg(test)]
    let found = found.or_else(|| find(crate::plugins::FIXTURE_BUNDLES));
    found
}

/// Providers whose plugin declares a `defineAgent` contract and ships a
/// planner bundle. Production has none until an adapter plugin lands.
static SPECS: LazyLock<Vec<Spec>> = LazyLock::new(|| {
    #[allow(unused_mut)]
    let mut contracts = manifest(include_str!(concat!(env!("OUT_DIR"), "/agents.json"))).agents;
    #[cfg(test)]
    contracts.extend(manifest(FIXTURES).agents);
    contracts
        .into_iter()
        .map(|c| {
            let bundle = bundle(&c.id).expect("cloud agent plugin without index.ts");
            Spec::new(c, bundle).expect("invalid bundled cloud agent contract")
        })
        .collect()
});

#[cfg(test)]
const FIXTURES: &str = include_str!(concat!(env!("OUT_DIR"), "/agent-fixtures.json"));

pub fn spec(id: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.id == id)
}

/// The fixture provider declared in packages/sdk/fixtures/agent.
#[cfg(test)]
pub(crate) fn fixture() -> &'static Spec {
    spec("agent_fixture").expect("agent fixture")
}

/// The fixture's Apps setup entry and planner, for host tests.
#[cfg(test)]
pub(crate) fn fixture_setup() -> crate::settings::setup::Setup {
    let setup = manifest(FIXTURES).setup.expect("fixture setup");
    crate::settings::setup::Setup {
        registry: crate::settings::setup::manifest::Registry::load(
            &setup.to_string(),
            &[("agent_fixture", fixture().bundle)],
        )
        .expect("valid fixture setup"),
        reads: std::sync::Arc::new(FixtureReads),
    }
}

/// The fixture setup declares no plugin reads (its only option source is
/// the host's channel list), so its reader serves it and refuses any read.
#[cfg(test)]
struct FixtureReads;

#[cfg(test)]
#[async_trait::async_trait]
impl crate::settings::setup::Reads for FixtureReads {
    async fn read(
        &self,
        _: &str,
        _: &str,
        _: &serde_json::Map<String, Value>,
        _: Option<&crate::settings::setup::values::Fields>,
    ) -> Result<Value> {
        anyhow::bail!("the agent fixture declares no reads")
    }

    fn serves(&self, plugin: &str) -> bool {
        plugin == "agent_fixture"
    }
}

pub const MAX_PROMPT: usize = 4000;
const MAX_BODY: usize = 16 * 1024;
const MAX_SUMMARY: usize = 1500;
const MAX_LINK: usize = 512;
const STATUSES: [&str; 6] = [
    "queued",
    "running",
    "waiting",
    "completed",
    "failed",
    "cancelled",
];

pub fn task_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn prompt(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_PROMPT
        && !text.chars().any(|c| c.is_control() && c != '\n')
}

/// A proposed launch. `provider` comes from the manifest binding, never the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub provider: String,
    pub prompt: String,
}

/// A status lookup for the requester's latest task or one task ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub provider: String,
    pub task_id: Option<String>,
}

/// Model-facing arguments. Field names match the SDK fixture declarations.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartArgs {
    pub prompt: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusArgs {
    pub task_id: Option<String>,
}

impl Start {
    pub fn valid(&self) -> bool {
        spec(&self.provider).is_some() && prompt(&self.prompt)
    }
}

impl Status {
    pub fn valid(&self) -> bool {
        spec(&self.provider).is_some() && self.task_id.as_deref().is_none_or(task_id)
    }
}

/// A saved connection. Only host code sees the key.
pub struct Connection {
    /// The `plugin_settings` revision. Rotation and every save bump it.
    pub revision: i64,
    pub key: Zeroizing<String>,
    pub channel: String,
    pub target: String,
    pub expires_on: Option<NaiveDate>,
}

impl Connection {
    fn usable(&self, spec: &Spec, channel: &str) -> bool {
        self.channel == channel
            && spec.target.check(&self.target)
            && self
                .expires_on
                .is_none_or(|day| day >= chrono::Utc::now().date_naive())
    }
}

async fn admin(app: &App, job: &Job) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM dashboard_owner WHERE team_id=$1 AND actor=$2
         UNION ALL SELECT FROM dashboard_admin WHERE team_id=$1 AND actor=$2)",
    )
    .bind(&job.team_id)
    .bind(&job.actor)
    .fetch_one(&app.db)
    .await?)
}

fn text<'a>(values: &'a serde_json::Map<String, Value>, id: &str) -> Option<&'a str> {
    values.get(id).and_then(Value::as_str)
}

/// The saved connection from the shared Apps settings and vault. A missing,
/// half-saved, stale-schema or malformed one is `None`: nothing runs.
/// Removal or rotation takes effect on the next check without a restart.
async fn connection(app: &App, spec: &Spec) -> Result<Option<Connection>> {
    let Some(entry) = app.setup.registry.entry(&spec.id) else {
        return Ok(None);
    };
    if !spec.matches(entry) {
        return Ok(None);
    }
    let saved = crate::settings::setup::store::Pg(app.clone())
        .load(entry, SHARED)
        .await?;
    if saved.revision == 0 || saved.schema_revision != entry.revision {
        return Ok(None);
    }
    let f = &spec.fields;
    let key = saved
        .credentials
        .get(&spec.auth)
        .and_then(|c| c.get("api_key"))
        .and_then(|k| std::str::from_utf8(k).ok())
        .filter(|k| !k.is_empty());
    let (Some(key), Some(channel), Some(target)) = (
        key,
        text(&saved.values, &f.channel),
        text(&saved.values, &f.target),
    ) else {
        return Ok(None);
    };
    let expires_on = match f.expires.as_deref().and_then(|id| text(&saved.values, id)) {
        None | Some("") => None,
        Some(day) => match NaiveDate::parse_from_str(day, "%Y-%m-%d") {
            Ok(day) => Some(day),
            // An unreadable expiry fails closed.
            Err(_) => return Ok(None),
        },
    };
    Ok(Some(Connection {
        revision: saved.revision,
        key: Zeroizing::new(key.to_owned()),
        channel: channel.to_owned(),
        target: target.to_owned(),
        expires_on,
    }))
}

/// Bind a saved cloud agent setup to its channel and target, or unbind it
/// after a disconnect (`revision` 0), inside the settings transaction. The
/// database derives the channel grants from the binding. Setups of other
/// plugins are left alone.
pub(crate) async fn bind(
    tx: &mut sqlx::PgConnection,
    team: &str,
    plugin: &str,
    connection: &str,
    revision: i64,
) -> Result<()> {
    let Some(spec) = spec(plugin) else {
        return Ok(());
    };
    if revision == 0 {
        sqlx::query(
            "DELETE FROM agent_bindings WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3",
        )
        .bind(team)
        .bind(plugin)
        .bind(connection)
        .execute(&mut *tx)
        .await?;
        return Ok(());
    }
    let values: Value = sqlx::query_scalar(
        "SELECT settings FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3",
    )
    .bind(team)
    .bind(plugin)
    .bind(connection)
    .fetch_one(&mut *tx)
    .await?;
    let channel = values[&spec.fields.channel].as_str().unwrap_or_default();
    let target = values[&spec.fields.target].as_str().unwrap_or_default();
    // Values were validated against the setup entry. The target format is the
    // contract's own check, so a mismatch saves nothing usable.
    ensure!(
        !channel.is_empty() && spec.target.check(target),
        "invalid cloud agent binding"
    );
    sqlx::query(
        "INSERT INTO agent_bindings(team_id,plugin_id,connection_id,channel,target,revision)
         VALUES ($1,$2,$3,$4,$5,$6)
         ON CONFLICT (team_id,plugin_id,connection_id) DO UPDATE SET
           channel=excluded.channel,target=excluded.target,revision=excluded.revision",
    )
    .bind(team)
    .bind(plugin)
    .bind(connection)
    .bind(channel)
    .bind(target)
    .bind(revision)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The workspace whose grants decide the tools offered to this requester.
/// Cloud agent grants apply only to Hoot admins and only while the saved
/// connection is usable, so other people never see paid tools. Policy still
/// decides every call from the unfiltered live grants.
pub(crate) async fn offered(app: &App, job: &Job, mut w: Workspace) -> Workspace {
    let agent = |g: &crate::Grant| g.capabilities.iter().any(|c| c == CAPABILITY);
    if !w.grants.iter().any(agent) {
        return w;
    }
    let admin = admin(app, job).await.unwrap_or(false);
    let mut usable = Vec::new();
    for spec in SPECS.iter() {
        if admin
            && connection(app, spec)
                .await
                .ok()
                .flatten()
                .is_some_and(|c| c.usable(spec, &job.channel))
        {
            usable.push(spec.id.as_str());
        }
    }
    w.grants
        .0
        .retain(|g| !agent(g) || usable.contains(&g.plugin.as_str()));
    w
}

/// Recheck the audience, the live channel grant for `access`, admin access
/// and the connection. Returns the connection only when all still hold.
async fn authorize(
    app: &App,
    job: &Job,
    spec: &'static Spec,
    access: Access,
) -> Result<Connection, Failure> {
    policy::verify_audience(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let w = crate::queue::live_workspace(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let request = policy::Request::plugin(job, &spec.id, access);
    let granted = w
        .grant(&spec.id, access)
        .is_some_and(|g| g.capabilities.iter().any(|c| c == CAPABILITY));
    if !granted
        || !policy::allow(app, &w, &request, &app.db)
            .await
            .unwrap_or(false)
        || !admin(app, job).await.unwrap_or(false)
    {
        return Err(Failure::Revoked);
    }
    let c = connection(app, spec)
        .await
        .map_err(|_| Failure::Revoked)?
        .filter(|c| c.usable(spec, &job.channel))
        .ok_or(Failure::Revoked)?;
    // The grant the run uses must name this exact connection revision and target.
    let live = w.grant(&spec.id, access).ok_or(Failure::Revoked)?;
    if live.revision != c.revision || live.resource["target"].as_str() != Some(&c.target) {
        return Err(Failure::Revoked);
    }
    Ok(c)
}

/// Run one planner step in a fresh QuickJS heap and return `done.data`
/// or `launch.body`. The plugin never receives the key.
async fn step(spec: &Spec, input: Value, kind: &str) -> Result<Value> {
    let out = crate::plugins::run(
        &crate::plugins::Bundle {
            id: spec.plugin,
            source: spec.bundle,
        },
        input,
    )
    .await?;
    let map = out.as_object().context("invalid step")?;
    ensure!(map.len() == 1, "invalid step");
    let value = map.get(kind).context("unexpected step")?;
    Ok(match kind {
        "launch" => value["body"].clone(),
        _ => value["data"].clone(),
    })
}

fn carries(value: &Value, text: &str) -> bool {
    match value {
        Value::String(s) => s == text,
        Value::Array(a) => a.iter().any(|v| carries(v, text)),
        Value::Object(o) => o.values().any(|v| carries(v, text)),
        _ => false,
    }
}

fn body_ok(body: &Value, prompt: &str, target: &str) -> bool {
    body.is_object()
        && serde_json::to_vec(body).is_ok_and(|b| b.len() <= MAX_BODY)
        && carries(body, prompt)
        && carries(body, target)
}

/// Plain text for Slack and the database: no control characters, no key,
/// bounded length. Slack rendering escapes markup separately.
pub(crate) fn clean(text: &str, key: &str, max: usize) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect();
    let text = if key.len() >= 8 && text.contains(key) {
        text.replace(key, "[redacted]")
    } else {
        text
    };
    text.trim().chars().take(max).collect()
}

/// Keep a link only under the provider's reviewed web origin.
pub(crate) fn link(spec: &Spec, raw: Option<&str>) -> String {
    raw.filter(|l| {
        l.len() <= MAX_LINK
            && l.starts_with(&spec.web)
            && !l.chars().any(|c| c.is_whitespace() || c.is_control())
            && !l.contains(['<', '>', '|'])
            && url::Url::parse(l).is_ok_and(|u| u.scheme() == "https")
    })
    .unwrap_or_default()
    .to_owned()
}

fn status_of(data: &Value) -> Option<&'static str> {
    let s = data["status"].as_str()?;
    STATUSES.iter().copied().find(|x| *x == s)
}

/// Draft a launch for confirmation. Nothing is sent to the provider.
pub(crate) async fn prepare(app: &App, job: &Job, start: &Start) -> Result<Summary, Failure> {
    let spec = spec(&start.provider).ok_or(Failure::Model)?;
    if !start.valid() {
        return Err(Failure::Model);
    }
    if !job.mention {
        return Ok(Summary {
            data: json!({"clarification":format!("Mention @Hoot and ask directly to start a {} task.", spec.label)}),
            link: String::new(),
        });
    }
    let c = authorize(app, job, spec, Access::Write).await?;
    // One ID per approval, fixed before the body is shown, so the confirmed
    // request is exactly what is sent and every delivery reuses the ID.
    let request = Uuid::new_v4().to_string();
    let body = step(
        spec,
        json!({"operation":"start","args":{"prompt":start.prompt,"target":c.target,
            "request_id":request},"results":[]}),
        "launch",
    )
    .await
    .map_err(|_| Failure::App(&spec.label))?;
    if !body_ok(&body, &start.prompt, &c.target) {
        return Err(Failure::App(&spec.label));
    }
    Ok(Summary {
        data: json!({
            "provider": spec.id,
            "target": c.target,
            "prompt": start.prompt,
            "body": body,
            "request_id": request,
            "credential_revision": c.revision,
            "expires_on": c.expires_on.map(|d| d.to_string()),
        }),
        link: String::new(),
    })
}

/// The confirmation text. Shows provider, destination, target, the exact
/// prompt, the other request fields, side effects and the billing notice.
pub(crate) fn describe(start: &Start, target: &Value) -> Result<String> {
    let spec = spec(&start.provider).context("unknown provider")?;
    let configured = target["target"].as_str().context("target")?;
    ensure!(
        target["prompt"].as_str() == Some(start.prompt.as_str()),
        "prompt mismatch"
    );
    let mut settings = target["body"].clone();
    replace(&mut settings, &start.prompt, "(prompt above)");
    replace(&mut settings, configured, "(target above)");
    if let Some(request) = target["request_id"].as_str() {
        replace(&mut settings, request, "(Hoot request ID)");
    }
    Ok(format!(
        "Start a billable {label} cloud agent task\nProvider: {label}\nDestination: POST {api}{path}\nTarget: {configured}\nPrompt:\n{prompt}\nRequest fields: {settings}\nSide effects: {effects}\nCost: The provider bills this run to the connected account. Hoot sends it once after you confirm and never retries the launch.",
        label = spec.label,
        api = spec.api,
        path = spec.start,
        prompt = start.prompt,
        effects = spec.side_effects,
    ))
}

fn replace(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(s) if s == from => *s = to.to_owned(),
        Value::Array(a) => a.iter_mut().for_each(|v| replace(v, from, to)),
        Value::Object(o) => o.values_mut().for_each(|v| replace(v, from, to)),
        _ => {}
    }
}

/// How a launch request ended. Only `Rejected` proves nothing started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchError {
    Rejected,
    Unknown,
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Rejected => "launch rejected",
            Self::Unknown => "launch outcome unknown",
        })
    }
}

impl std::error::Error for LaunchError {}

/// Execute a consumed proposal once. `proposal` is the queue run that held
/// it, so a second delivery of the same approval cannot start another task.
pub(crate) async fn launch(
    app: &App,
    job: &Job,
    proposal: Uuid,
    start: &Start,
    target: &Value,
) -> Result<String> {
    ensure!(start.valid(), "invalid proposal");
    let spec = spec(&start.provider).context("unknown provider")?;
    let none = |why: &str| Ok(format!("{why} No {} task was started.", spec.label));
    let Ok(c) = authorize(app, job, spec, Access::Write).await else {
        return none(
            "This channel, your admin access or the connection changed since the proposal, or the connection was removed or expired.",
        );
    };
    let body = &target["body"];
    if target["credential_revision"].as_i64() != Some(c.revision)
        || target["target"].as_str() != Some(c.target.as_str())
        || target["prompt"].as_str() != Some(start.prompt.as_str())
        || !body_ok(body, &start.prompt, &c.target)
    {
        return none("The connection changed after this proposal. Request a fresh proposal.");
    }
    let Some(id) = target["request_id"]
        .as_str()
        .and_then(|r| Uuid::parse_str(r).ok())
        .filter(|r| target["request_id"].as_str() == Some(r.to_string().as_str()))
    else {
        return none("This proposal predates the current task format. Request a fresh proposal.");
    };
    let digest = format!("{:x}", Sha256::digest(start.prompt.as_bytes()));
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO agent_tasks(id,team_id,generation,scope_revision,channel,root,actor,provider,
            credential_revision,proposal,target,prompt_sha256,status)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,'launching')
         ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(id)
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(job.scope_revision)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(&job.actor)
    .bind(&spec.id)
    .bind(c.revision)
    .bind(proposal)
    .bind(&c.target)
    .bind(digest)
    .fetch_optional(&app.db)
    .await?;
    if inserted.is_none() {
        return none("This approval was already used.");
    }
    tracing::info!(provider = %spec.id, task = %id, "cloud agent launch");
    let outcome = app
        .providers
        .agent_start(spec, &c.key, &id.to_string(), body)
        .await;
    let response = match outcome {
        Ok(data) => data,
        Err(e) => {
            let rejected = e == LaunchError::Rejected;
            record(
                app,
                id,
                None,
                if rejected { "rejected" } else { "unknown" },
                "",
                "",
            )
            .await?;
            return Ok(if rejected {
                format!(
                    "{} refused the request. No task was started. Ask again for a fresh proposal.",
                    spec.label
                )
            } else {
                format!(
                    "I couldn’t confirm whether the {} task started. Check the provider before trying again. I won’t retry this launch.",
                    spec.label
                )
            });
        }
    };
    let projected = step(
        spec,
        json!({"operation":"start","args":{"prompt":start.prompt,"target":c.target,
            "request_id":id.to_string()},"results":[response]}),
        "done",
    )
    .await
    .ok()
    .and_then(|d| {
        let ids: RemoteIds = serde_json::from_value(d["ids"].clone()).ok()?;
        spec.status_paths(&ids)?;
        Some((ids, status_of(&d)?, link(spec, d["link"].as_str())))
    });
    let Some((ids, status, url)) = projected else {
        record(app, id, None, "unknown", "", "").await?;
        return Ok(format!(
            "{} accepted the request but its response could not be verified. Check the provider before trying again. I won’t retry this launch.",
            spec.label
        ));
    };
    let remote = spec.primary(&ids).context("task ID")?.to_owned();
    record(app, id, Some((&remote, &ids)), status, "", &url).await?;
    Ok(format!(
        "Started {} task {remote} on {}. Status: {status}. Ask me for its status in this thread.{}",
        spec.label,
        c.target,
        if url.is_empty() {
            String::new()
        } else {
            format!("\n{url}")
        }
    ))
}

async fn record(
    app: &App,
    id: Uuid,
    ids: Option<(&str, &RemoteIds)>,
    status: &str,
    summary: &str,
    link: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE agent_tasks SET remote_id=COALESCE($2,remote_id),
            remote_ids=COALESCE($6,remote_ids),status=$3,
            summary=$4,link=$5,updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(ids.map(|(primary, _)| primary))
    .bind(status)
    .bind(summary)
    .bind(link)
    .bind(ids.map(|(_, all)| sqlx::types::Json(all)))
    .execute(&app.db)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    remote_id: Option<String>,
    remote_ids: Option<sqlx::types::Json<RemoteIds>>,
    status: String,
    target: String,
}

/// Read the requester's task in this thread, scoped to the current
/// connection revision. Transient provider failures are retried as reads.
pub(crate) async fn status(app: &App, job: &Job, s: &Status) -> Result<Summary, Failure> {
    let spec = spec(&s.provider).ok_or(Failure::Model)?;
    if !s.valid() {
        return Err(Failure::Model);
    }
    let c = authorize(app, job, spec, Access::Read).await?;
    let row = sqlx::query_as::<_, Row>(
        "SELECT id,remote_id,remote_ids,status,target FROM agent_tasks
         WHERE team_id=$1 AND generation=$2 AND scope_revision=$3 AND channel=$4 AND root=$5
           AND actor=$6 AND provider=$7 AND credential_revision=$8
           AND ($9::text IS NULL OR remote_id=$9)
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(job.scope_revision)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(&job.actor)
    .bind(&spec.id)
    .bind(c.revision)
    .bind(s.task_id.as_deref())
    .fetch_optional(&app.db)
    .await
    .map_err(|_| Failure::Revoked)?;
    let empty = String::new;
    let Some(row) = row else {
        return Ok(Summary {
            data: json!({"provider":spec.id,"task":null,
                "note":"No task you started in this thread with the current connection."}),
            link: empty(),
        });
    };
    let (Some(remote), Some(sqlx::types::Json(ids))) = (row.remote_id, row.remote_ids) else {
        return Ok(Summary {
            data: json!({"provider":spec.id,"target":row.target,"status":row.status,
                "note":"The launch outcome was never confirmed. Check the provider directly."}),
            link: empty(),
        });
    };
    let data = app
        .providers
        .agent_status(spec, &c.key, &ids)
        .await
        .ok()
        .filter(|d| d.len() == spec.status.len())
        .ok_or(Failure::App(&spec.label))?;
    let projected = step(
        spec,
        json!({"operation":"status","args":{"ids":ids},"results":data}),
        "done",
    )
    .await
    .map_err(|_| Failure::App(&spec.label))?;
    let state = status_of(&projected).ok_or(Failure::App(&spec.label))?;
    let summary = clean(
        projected["summary"].as_str().unwrap_or_default(),
        &c.key,
        MAX_SUMMARY,
    );
    let url = link(spec, projected["link"].as_str());
    record(app, row.id, None, state, &summary, &url)
        .await
        .map_err(|_| Failure::Revoked)?;
    Ok(Summary {
        data: json!({"provider":spec.id,"task_id":remote,"target":row.target,
            "status":state,"summary":summary}),
        link: url,
    })
}

#[cfg(test)]
mod tests;
