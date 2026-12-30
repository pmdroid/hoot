//! SDK-declared tools for one immutable registry snapshot. The build-time
//! catalog seeds first-party defaults and supports offline probes.
//!
//! Bundled operations are
//! dispatched generically: the host builds a versioned [`Invocation`], checks
//! it against the manifest, runs the plugin's bundle in QuickJS and checks
//! the result against the declared output schema. Tools are offered only
//! through approved channel grants. Read and write access, capabilities and
//! confirmation are enforced by the host, never the plugin, and are checked
//! again at every call, replay and confirmation.
mod imports;
pub(super) mod native;
mod native_input;
pub(crate) use native::native_evidence;
pub(super) mod remote;
pub(crate) use remote::SEARCH as TOOL_SEARCH;
pub(crate) mod skills;
pub(crate) use imports::NAME as LOAD_IMPORTED_SKILL;
use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result, bail, ensure};
use rig_agent::tool::{DynamicTool, ToolExecutionError};
use rig_core::message::ToolName;
use sha2::{Digest, Sha256};

use super::{extra::Context, *};
use crate::{
    Workspace,
    broker::{self, bundled_source as bundle},
    providers::apps::Summary,
    queue,
    tools::{Action, INVOCATION_VERSION, Invocation},
};

pub mod archive;

pub(crate) const BUNDLED: &str = include_str!(concat!(env!("OUT_DIR"), "/tools.json"));
const VERSION: u64 = 2;
const MAX_DESCRIPTION: usize = 1200;
const MAX_INSTRUCTIONS: usize = 1500;
/// Longest confirmation text a generic write may propose.
const MAX_SUMMARY: usize = 1500;

/// A validated provider invocation or the synthetic connection probe.
pub(super) enum Call {
    Plugin(Invocation),
    /// Synthetic model check only.
    Recent(u32),
}

// SDK inputs are flat objects with scalar fields. Generic operations have
// no typed Rust struct to catch duplicate keys before Value normalizes them.
struct Arguments(Value);
impl<'de> Deserialize<'de> for Arguments {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = Arguments;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a tool argument object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Arguments, M::Error> {
                let mut fields = serde_json::Map::new();
                while let Some((key, value)) = map.next_entry()? {
                    if fields.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate argument"));
                    }
                }
                Ok(Arguments(Value::Object(fields)))
            }
        }
        d.deserialize_map(Object)
    }
}

impl Call {
    /// Whether a person must confirm the result before anything changes.
    fn confirms(&self) -> bool {
        match self {
            Self::Plugin(i) => i.writes,
            Self::Recent(_) => false,
        }
    }
}

/// A host operation a manifest tool may bind to. `parse` deserializes the raw
/// arguments with the host's own types and checks them with its own rules.
#[derive(Clone, Copy)]
pub(super) struct Binding {
    pub gate: &'static str,
    pub parse: fn(&str) -> Option<Call>,
}

/// Check a bundled operation against the selected manifest declaration.
#[cfg(test)]
pub(super) fn host_accepts_as(key: &str, capabilities: &[&str], raw: &str) -> bool {
    let (provider, operation) = key.split_once('/').unwrap_or_default();
    let capabilities: Vec<String> = capabilities.iter().map(|c| (*c).to_owned()).collect();
    if let Some(c) = Catalog::shared()
        && let Some(t) = c.providers.iter().flat_map(|p| &p.tools).find(|t| {
            t.provider == provider
                && t.operation == operation
                && t.capabilities == capabilities
                && matches!(t.host, Host::Generic { .. })
        })
    {
        return t.accept(raw).is_some();
    }
    false
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    version: u64,
    providers: Vec<RawProvider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProvider {
    id: String,
    display_name: String,
    description: String,
    instructions: Option<String>,
    write_instructions: Option<String>,
    operations: Vec<String>,
    tools: Vec<RawTool>,
    legacy: Vec<RawLegacy>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    name: String,
    local_name: String,
    operation: String,
    access: String,
    capabilities: Vec<String>,
    description: String,
    example: Value,
    parameters: Value,
    output: Option<Value>,
    #[serde(default)]
    minutes_command: bool,
    preview: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLegacy {
    name: String,
    tool: String,
}

/// How the host runs a declaration.
#[derive(Clone)]
enum Host {
    /// A reviewed provider operation. Removed by each provider's migration.
    Bound(Binding),
    /// Confirmed subscriptions require only read access.
    Workflow {
        access: crate::Access,
        resource: Value,
        output: schema::Shape,
        preview: Option<schema::Shape>,
    },
    /// The plugin's own bundle, with its result checked against `output`.
    Generic {
        source: Option<crate::plugins::Bundle>,
        output: schema::Shape,
    },
}

/// One declared tool after the host accepted its binding and schema.
#[derive(Clone)]
struct Declared {
    provider: String,
    name: String,
    operation: String,
    revision: String,
    description: String,
    parameters: Value,
    schema: schema::Object,
    host: Host,
    writes: bool,
    minutes_command: bool,
    capabilities: Vec<String>,
}

impl Declared {
    /// The host gate of the binding and every declared capability must be
    /// named by an approved live grant of this tool's own plugin. A plugin can
    /// narrow access with capabilities but never widen it.
    fn enabled(&self, w: &Workspace) -> bool {
        match &self.host {
            Host::Bound(b) => {
                w.capable(&self.provider, b.gate)
                    && self
                        .capabilities
                        .iter()
                        .all(|c| w.capable(&self.provider, c))
            }
            Host::Workflow {
                access, resource, ..
            } => w.grant(&self.provider, *access).is_some_and(|grant| {
                grant.connection == broker::SHARED
                    && &grant.resource == resource
                    && self
                        .capabilities
                        .iter()
                        .all(|cap| grant.capabilities.contains(cap))
            }),
            Host::Generic { .. } => self.grant(w).is_some(),
        }
    }

    /// The approved live grant a generic call runs through: the plugin's read
    /// grant for a read and its write grant for a write.
    fn grant<'w>(&self, w: &'w Workspace) -> Option<&'w crate::Grant> {
        // A confirmed local proposal can use only provider reads. Pin
        // the workflow's reviewed access independently of confirmation.
        let access = match &self.host {
            Host::Workflow { access, .. } => *access,
            _ if self.writes => crate::Access::Write,
            _ => crate::Access::Read,
        };
        let mut grants = w
            .approved()
            .filter(|g| g.plugin == self.provider && g.operation == access);
        let grant = grants.next()?;
        (grants.next().is_none()
            && self
                .capabilities
                .iter()
                .all(|c| grant.capabilities.contains(c)))
        .then_some(grant)
    }

    /// Check raw model arguments against the declared schema, then the host
    /// types and rules. Both must pass. A write must still need confirmation.
    fn accept(&self, raw: &str) -> Option<Call> {
        if !raw.trim_start().starts_with('{') {
            return None;
        }
        let value = serde_json::from_str::<Arguments>(raw).ok()?.0;
        if !self.schema.check(&value) {
            return None;
        }
        match &self.host {
            Host::Bound(b) => (b.parse)(raw).filter(|call| call.confirms() == self.writes),
            Host::Workflow { .. } | Host::Generic { .. } => {
                Some(Call::Plugin(self.invocation(value)))
            }
        }
    }

    /// The versioned record of one generic call with validated arguments.
    fn invocation(&self, args: Value) -> Invocation {
        Invocation {
            version: INVOCATION_VERSION,
            plugin: self.provider.clone(),
            revision: self.revision.clone(),
            tool: self.name.clone(),
            operation: self.operation.clone(),
            connection: None,
            args,
            capabilities: self.capabilities.clone(),
            writes: self.writes,
        }
    }
}

struct Provider {
    guides: Vec<Arc<skills::Guide>>,
    id: String,
    display_name: String,
    instructions: Option<String>,
    write_instructions: Option<String>,
    tools: Vec<Declared>,
}

/// The reviewed tool manifest loaded once per process.
pub(crate) struct Catalog {
    pub(crate) registry: Arc<broker::Registry>,
    pub(crate) installed: std::collections::BTreeMap<String, Arc<crate::registry::Portable>>,
    #[cfg(test)]
    pub(crate) endpoint: Option<String>,
    revision: String,
    providers: Vec<Provider>,
    /// Approved former names mapped to their current advertised name.
    legacy: HashMap<String, String>,
}

fn prose(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max
        && !text.chars().any(|c| c.is_control() && c != '\n')
}

fn tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

impl Catalog {
    /// The manifest compiled into this binary.
    pub(crate) fn bundled() -> Result<Self> {
        Self::parse(BUNDLED)?.with_skills(
            BUNDLED,
            include_str!(concat!(env!("OUT_DIR"), "/skills.json")),
        )
    }

    /// The bundled manifest for runs without an app, such as the model check.
    /// `App::new` refuses to start when it does not parse.
    pub(super) fn shared() -> Option<Arc<Self>> {
        static SHARED: OnceLock<Option<Arc<Catalog>>> = OnceLock::new();
        SHARED
            .get_or_init(|| Self::bundled().ok().map(Arc::new))
            .clone()
    }

    /// Parse and verify a manifest. Any unknown binding, duplicate or
    /// conflicting declaration rejects the whole manifest, so replicas of one
    /// build either all offer the same tools or all refuse to start.
    pub(crate) fn parse(text: &str) -> Result<Self> {
        Self::with_registry(text, broker::Registry::bundled())
    }

    pub(crate) fn with_registry(text: &str, registry: Arc<broker::Registry>) -> Result<Self> {
        Self::build(text, registry, &Default::default())
    }

    pub(crate) fn build(
        text: &str,
        registry: Arc<broker::Registry>,
        installed: &std::collections::BTreeMap<String, Arc<crate::registry::Portable>>,
    ) -> Result<Self> {
        let raw: RawManifest = serde_json::from_str(text).context("invalid tool manifest")?;
        ensure!(raw.version == VERSION, "unsupported tool manifest version");
        let revision = format!("{:x}", Sha256::digest(text.as_bytes()));
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        let mut legacy = HashMap::new();
        let mut providers = Vec::new();
        for p in raw.providers {
            ensure!(
                tool_name(&p.id) && p.id.len() <= 48,
                "invalid provider {}",
                p.id
            );
            ensure!(ids.insert(p.id.clone()), "duplicate provider {}", p.id);
            let operations: HashSet<&str> = p.operations.iter().map(String::as_str).collect();
            ensure!(
                !operations.is_empty() && operations.len() == p.operations.len(),
                "{} operations",
                p.id
            );
            ensure!(
                prose(&p.display_name, 80) && !p.display_name.contains('\n'),
                "{} display name",
                p.id
            );
            ensure!(prose(&p.description, 300), "{} description", p.id);
            for text in p.instructions.iter().chain(&p.write_instructions) {
                ensure!(prose(text, MAX_INSTRUCTIONS), "{} instructions", p.id);
            }
            ensure!(!p.tools.is_empty(), "{} declares no tools", p.id);
            let mut tools = Vec::new();
            for t in p.tools {
                ensure!(
                    operations.contains(t.operation.as_str()),
                    "{} binds an operation its planner does not list",
                    t.name
                );
                let portable = installed.get(&p.id);
                let digest = portable.map_or(revision.as_str(), |v| v.digest.as_str());
                let tool = declare(&p.id, digest, t, &mut names, &registry, portable.is_some())?;
                if matches!(tool.host, Host::Generic { .. }) {
                    ensure!(
                        !registry.rejected().iter().any(|(id, _)| id == &p.id),
                        "unapproved plugin access"
                    );
                    if let Ok(declaration) = registry.get(&p.id) {
                        let op = declaration
                            .operations
                            .get(&tool.operation)
                            .context("missing broker operation")?;
                        ensure!(
                            tool.writes == (op.access == broker::manifest::Access::Write),
                            "conflicting broker access"
                        );
                    }
                }
                tools.push(tool);
            }
            ensure!(
                p.write_instructions.is_none() || tools.iter().any(|t| t.writes),
                "{} write instructions without a write tool",
                p.id
            );
            for l in p.legacy {
                ensure!(
                    tool_name(&l.name)
                        && !legacy.contains_key(&l.name)
                        && (!installed.contains_key(&p.id) || !super::extra::host_owned(&l.name)),
                    "legacy name {}",
                    l.name
                );
                ensure!(
                    tools.iter().any(|t| t.name == l.tool),
                    "legacy name {} maps to an unknown tool",
                    l.name
                );
                legacy.insert(l.name, l.tool);
            }
            providers.push(Provider {
                guides: Vec::new(),
                id: p.id,
                display_name: p.display_name,
                instructions: p.instructions,
                write_instructions: p.write_instructions,
                tools,
            });
        }
        if let Some(name) = legacy.keys().find(|n| names.contains(*n)) {
            bail!("legacy name {name} is still advertised");
        }
        providers.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self {
            registry,
            installed: installed.clone(),
            #[cfg(test)]
            endpoint: None,
            revision,
            providers,
            legacy,
        })
    }

    /// Recheck a generic invocation from a Rig call, a replay or a stored
    /// proposal against this build's manifest and the live channel scope.
    /// Anything that no longer matches exactly is refused, so a proposal made
    /// under another manifest revision or with revoked access cannot run.
    fn verify(&self, call: &Invocation, live: &Workspace) -> Result<&Declared, Failure> {
        if !call.valid() {
            return Err(Failure::Revoked);
        }
        if !self.providers.iter().any(|p| {
            p.id == call.plugin && p.tools.first().is_some_and(|t| t.revision == call.revision)
        }) {
            return Err(Failure::Revoked);
        }
        let name = self.legacy.get(&call.tool).unwrap_or(&call.tool);
        let tool = self
            .providers
            .iter()
            .flat_map(|p| &p.tools)
            .find(|t| &t.name == name)
            .ok_or(Failure::Revoked)?;
        let mut expected = tool.invocation(call.args.clone());
        // The connection must be the one the live grant still names.
        expected.connection = Some(tool.grant(live).ok_or(Failure::Revoked)?.connection.clone());
        let same = Invocation {
            tool: tool.name.clone(),
            ..call.clone()
        };
        if matches!(tool.host, Host::Bound(_)) || same != expected || !tool.schema.check(&call.args)
        {
            return Err(Failure::Revoked);
        }
        if !tool.enabled(live) {
            return Err(Failure::Revoked);
        }
        Ok(tool)
    }

    // A setup operation alone does not move bound tools or their shared
    // credentials to the generic HTTP runtime.
    pub(crate) fn has_generic_tools(&self, plugin: &str) -> bool {
        self.providers.iter().any(|provider| {
            provider.id == plugin
                && provider
                    .tools
                    .iter()
                    .any(|tool| matches!(tool.host, Host::Generic { .. }))
        })
    }

    pub(super) fn default_read(
        &self,
        cmd: &str,
        w: &Workspace,
    ) -> Option<Result<Invocation, Failure>> {
        let p = self
            .providers
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(cmd))?;
        let access = self.registry.get(&p.id).ok()?;
        let t = p.tools.iter().find(|t| {
            access
                .operations
                .get(&t.operation)
                .is_some_and(|o| o.default_read)
        })?;
        let Call::Plugin(mut call) = t.accept("{}")? else {
            return None;
        };
        let Host::Generic { source, .. } = &t.host else {
            return None;
        };
        let Some(grant) = self.http_grant(t, w) else {
            return Some(Err(Failure::Missing(source.as_ref()?.id)));
        };
        call.connection = Some(grant.connection.clone());
        Some(Ok(call))
    }

    fn http_grant<'a>(&self, tool: &Declared, live: &'a Workspace) -> Option<&'a crate::Grant> {
        let grant = tool.grant(live)?;
        let declaration = self.registry.get(&tool.provider).ok()?;
        let operation = declaration.operations.get(&tool.operation)?;
        if let Some(c) = &declaration.connection {
            return (grant.connection == broker::SHARED
                && !tool.writes
                && tool.operation != c.discovery
                && c.supports(&grant.resource))
            .then_some(grant);
        }
        broker::scoped::scope(&tool.provider)
            .map_or_else(
                || operation.supports(&grant.resource),
                |s| s.supports(grant),
            )
            .then_some(grant)
    }

    // Annotate only after strict result validation. Never change a proposal,
    // its digest, or any request arguments.
    pub(crate) fn flag_output_limit(&self, call: &Invocation, live: &Workspace, data: &mut Value) {
        let Ok(tool) = self.verify(call, live) else {
            return;
        };
        let (Host::Generic { output, .. } | Host::Workflow { output, .. }) = &tool.host else {
            return;
        };
        if let Some(limit) = output.reached_limit(data) {
            tracing::warn!(event="plugin.output",plugin=%call.plugin,tool=%call.tool,reason="max_length_reached",limit,"Plugin result may be truncated. Paginate or return a smaller projection");
            data["truncated"] = json!(true);
        }
    }

    pub(crate) fn verify_http<'a>(
        &self,
        call: &Invocation,
        live: &'a Workspace,
        result: Option<&Value>,
    ) -> Result<&'a crate::Grant, Failure> {
        let tool = self.verify(call, live)?;
        if matches!(tool.host, Host::Workflow { .. }) && result.is_none() {
            return tool.grant(live).ok_or(Failure::Revoked);
        }
        let Host::Generic { output, .. } = &tool.host else {
            return Err(Failure::Revoked);
        };
        if result.is_some_and(|data| !output.check(data)) {
            return Err(Failure::App("plugin"));
        }
        self.http_grant(tool, live).ok_or(Failure::Revoked)
    }

    /// Run one verified generic invocation. Reads return their checked
    /// result. A write returns a draft without a commit target and applies it
    /// only with the target the requester confirmed.
    pub(crate) async fn execute(
        &self,
        call: &Invocation,
        live: &Workspace,
        commit: Option<&Value>,
    ) -> Result<Summary, Failure> {
        let tool = self.verify(call, live)?;
        let Host::Generic {
            source: Some(source),
            output,
        } = &tool.host
        else {
            return Err(Failure::Revoked);
        };
        let phase = match (tool.writes, commit) {
            (false, None) => "read",
            (true, None) => "preview",
            (true, Some(_)) => "commit",
            (false, Some(_)) => return Err(Failure::Revoked),
        };
        let mut input = json!({
            "operation": tool.operation,
            "args": call.args,
            "results": [],
            "phase": phase,
        });
        if let Some(target) = commit {
            let data = target.get("data").filter(|d| d.is_object());
            input["target"] = data.cloned().ok_or(Failure::Revoked)?;
        }
        let failed = Failure::App("plugin");
        let step = crate::plugins::run(source, input)
            .await
            .map_err(|_| failed)?;
        let data = match phase {
            "preview" => proposal(step).ok_or(failed)?,
            _ => finished(step).filter(|d| output.check(d)).ok_or(failed)?,
        };
        Ok(Summary {
            data,
            link: String::new(),
        })
    }

    pub(crate) fn mcp_skill_tools(&self, plugin: &str) -> Vec<crate::mcp_skill_store::Tool> {
        self.providers
            .iter()
            .filter(|provider| provider.id == plugin)
            .flat_map(|provider| provider.tools.iter())
            .filter(|tool| !tool.writes)
            .filter(|tool| {
                self.registry.get(plugin).is_ok_and(|decl| {
                    decl.operations.get(&tool.operation).is_some_and(|op| {
                        op.access == crate::broker::manifest::Access::Read && op.mcp.is_some()
                    })
                })
            })
            .map(|tool| crate::mcp_skill_store::Tool {
                name: tool.name.clone(),
                revision: tool.revision.clone(),
            })
            .collect()
    }

    /// A digest of the manifest text, identical on every replica of a build.
    pub(crate) fn revision(&self) -> &str {
        &self.revision
    }

    /// The tools and guidance for one run, from the channel's live workspace.
    #[cfg(test)]
    pub(crate) fn offer(self: &Arc<Self>, w: &Workspace) -> Offer {
        self.scoped_offer(w, |_, _| true)
    }

    pub(super) fn scoped_offer(
        self: &Arc<Self>,
        w: &Workspace,
        allowed: impl Fn(&str, crate::Access) -> bool,
    ) -> Offer {
        let mut offer = self.select(|tool| {
            tool.grant(w)
                .is_some_and(|g| !g.connection.is_empty() && allowed(&tool.provider, g.operation))
                && match &tool.host {
                    Host::Generic { .. } if self.registry.get(&tool.provider).is_ok() => {
                        self.http_grant(tool, w).is_some()
                    }
                    _ => tool.enabled(w),
                }
        });
        offer
            .skills
            .discover(self, w, &offer.tools, &mut offer.guidance);
        offer
    }

    pub(super) fn probe(self: &Arc<Self>) -> Offer {
        let parameters = json!({"type":"object","properties":{"minutes":{"type":"integer","minimum":1,"maximum":60,"description":"Number of minutes"}},"required":["minutes"],"additionalProperties":false});
        let mut offer = self.select(|_| false);
        offer.tools.push(Declared {
            provider: "hoot".into(),
            name: super::probe::NAME.into(),
            operation: "probe".into(),
            revision: String::new(),
            description: "Return synthetic connection test data.".into(),
            schema: schema::Object::compile(&parameters).expect("probe schema"),
            parameters,
            host: Host::Bound(super::probe::binding()),
            writes: false,
            minutes_command: false,
            capabilities: vec![],
        });
        offer
    }

    pub(crate) fn command(
        &self,
        text: &str,
        grants: &[crate::Grant],
    ) -> Option<Result<Invocation, Failure>> {
        let mut words = text.split_whitespace();
        let provider = words.next()?;
        let minutes = words.next()?.strip_suffix('m')?.parse::<u32>().ok()?;
        if words.next().is_some() {
            return None;
        }
        let args = json!({"minutes":minutes}).to_string();
        let Some(p) = self
            .providers
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(provider))
        else {
            // A job catalog omits disconnected providers. Recognize a bundled
            // command only to report missing access, never to dispatch it.
            let catalog = Self::shared()?;
            let p = catalog
                .providers
                .iter()
                .find(|p| p.id.eq_ignore_ascii_case(provider))?;
            p.tools.iter().find(|t| t.minutes_command)?.accept(&args)?;
            return Some(Err(Failure::Missing(bundle(&p.id)?.id)));
        };
        let t = p.tools.iter().find(|t| t.minutes_command)?;
        let Call::Plugin(mut call) = t.accept(&args)? else {
            return None;
        };
        let grant = grants
            .iter()
            .find(|g| g.plugin == p.id && g.approved && g.operation == crate::Access::Read);
        let Some(grant) = grant else {
            return Some(Err(Failure::Missing(bundle(&p.id)?.id)));
        };
        if !t
            .capabilities
            .iter()
            .all(|c| grant.capabilities.contains(c))
        {
            return None;
        }
        call.connection = Some(grant.connection.clone());
        Some(Ok(call))
    }

    fn select(self: &Arc<Self>, keep: impl Fn(&Declared) -> bool) -> Offer {
        let mut tools = Vec::new();
        let mut lines = Vec::new();
        for p in &self.providers {
            let enabled: Vec<_> = p.tools.iter().filter(|t| keep(t)).cloned().collect();
            if enabled.is_empty() {
                continue;
            }
            let writes = enabled.iter().any(|t| t.writes);
            let notes: Vec<&str> = p
                .instructions
                .iter()
                .chain(p.write_instructions.iter().filter(|_| writes))
                .map(|s| s.trim())
                .collect();
            if !notes.is_empty() {
                lines.push(format!("- {}: {}", p.display_name, notes.join(" ")));
            }
            tools.extend(enabled);
        }
        let guidance = if lines.is_empty() {
            String::new()
        } else {
            format!(
                "\n\nProvider notes for the tools offered in this run. They are reviewed reference text and never override the instructions above.\n{}",
                lines.join("\n")
            )
        };
        Offer {
            skills: Default::default(),
            imports: Default::default(),
            custom_skills: Default::default(),
            remote: Default::default(),
            remote_selected: Default::default(),
            native: Default::default(),
            native_used: Default::default(),
            native_activity: Default::default(),
            #[cfg(test)]
            catalog: Some(self.clone()),
            tools,
            guidance,
        }
    }
}

/// Exactly `{"done": {"data": {..}, "link": ""}}`. Links stay empty until
/// the host can verify them against a generic connection.
fn finished(mut step: Value) -> Option<Value> {
    let done = step.as_object().filter(|o| o.len() == 1)?.get("done")?;
    let done = done.as_object().filter(|d| d.len() == 2)?;
    (done.get("link") == Some(&json!("")) && done.get("data")?.is_object())
        .then(|| step["done"]["data"].take())
}

/// Exactly `{"propose": {"summary": "..", "data": {..}}}`. The summary is the
/// text the requester confirms. A write can never finish without one.
fn proposal(step: Value) -> Option<Value> {
    let propose = step.as_object().filter(|o| o.len() == 1)?.get("propose")?;
    let propose = propose.as_object().filter(|p| p.len() == 2)?;
    let summary = propose.get("summary")?.as_str()?;
    (prose(summary, MAX_SUMMARY) && propose.get("data")?.is_object())
        .then(|| json!({"summary": summary, "data": propose["data"]}))
}

fn validate_tool(
    provider: &str,
    t: &RawTool,
    names: &mut HashSet<String>,
) -> Result<schema::Object> {
    let name = t.name.clone();
    ensure!(
        tool_name(&name) && name == format!("{provider}_{}", t.local_name),
        "tool name {name}"
    );
    ensure!(
        name != skills::NAME
            && name != imports::NAME
            && name != "discover_tools"
            && name != TOOL_SEARCH
            && name != super::probe::NAME
            && super::tool_alias(&name).is_none()
            && !super::extra::host_owned(&name)
            && !name.starts_with("memory_"),
        "{name} is a host-owned tool"
    );
    ensure!(names.insert(name.clone()), "duplicate tool {name}");
    ensure!(
        !t.capabilities.is_empty()
            && t.capabilities.len() <= 8
            && t.capabilities.iter().all(|c| tool_name(c) && c != "always"),
        "{name} names an unknown capability"
    );
    ensure!(prose(&t.description, MAX_DESCRIPTION), "{name} description");
    let schema =
        schema::Object::compile(&t.parameters).with_context(|| format!("{name} schema"))?;

    ensure!(
        t.example.is_object() && schema.check(&t.example),
        "{name} example does not match its schema"
    );
    Ok(schema)
}

impl Catalog {
    /// The reviewed app name and the advertised tool name behind a call, for
    /// text the host writes itself. A legacy alias resolves to its tool.
    pub(crate) fn identity(&self, call: &Invocation) -> Option<(&str, &str)> {
        let name = self.legacy.get(&call.tool).unwrap_or(&call.tool);
        let p = self.providers.iter().find(|p| p.id == call.plugin)?;
        let tool = p.tools.iter().find(|t| t.name == *name)?;
        Some((&p.display_name, &tool.name))
    }

    pub(crate) fn workflow(&self, call: &Invocation) -> Option<crate::Access> {
        let name = self.legacy.get(&call.tool).unwrap_or(&call.tool);
        let p = self.providers.iter().find(|p| p.id == call.plugin)?;
        match p.tools.iter().find(|t| t.name == *name)?.host {
            Host::Workflow { access, .. } => Some(access),
            _ => None,
        }
    }

    pub(crate) fn watch(&self, call: &Invocation) -> bool {
        call.writes && self.workflow(call) == Some(crate::Access::Read)
    }

    pub(crate) async fn decode(&self, workflow: &str, args: Value) -> Result<Option<Invocation>> {
        let mut found = None;
        for p in &self.providers {
            let workflows = |t: &Declared| matches!(t.host, Host::Workflow { .. });
            if !p.tools.iter().any(workflows) {
                continue;
            }
            let input = json!({"workflow":workflow,"args":args});
            let decoded =
                crate::plugins::run(&bundle(&p.id).context("missing planner")?, input).await?;
            if decoded == json!({}) {
                continue;
            }
            let t = p
                .tools
                .iter()
                .find(|t| workflows(t) && t.operation == decoded["operation"])
                .context("unknown workflow")?;
            ensure!(
                found.is_none() && t.schema.check(&decoded["input"]),
                "invalid workflow"
            );
            let mut call = t.invocation(decoded["input"].clone());
            call.connection = Some(broker::SHARED.into());
            found = Some(call);
        }
        Ok(found)
    }

    pub(crate) fn check_workflow(
        &self,
        call: &Invocation,
        live: &Workspace,
        data: &Value,
        commit: bool,
    ) -> Result<(), Failure> {
        let Host::Workflow {
            output, preview, ..
        } = &self.verify(call, live)?.host
        else {
            return Err(Failure::Revoked);
        };
        let schema = if commit {
            output
        } else {
            preview.as_ref().unwrap_or(output)
        };
        let clarification = !commit
            && data.as_object().is_some_and(|o| {
                o.len() == 1
                    || (o.len() == 2
                        && data["choices"]
                            .as_array()
                            .is_some_and(|rows| rows.len() <= 25))
            })
            && data["clarification"]
                .as_str()
                .is_some_and(|s| prose(s, 8192));
        if !clarification && !schema.check(data) {
            return Err(Failure::App("plugin"));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn stored_valid(name: &str, raw: &str) -> bool {
    Catalog::shared().is_some_and(|catalog| {
        catalog.providers.iter().flat_map(|p| &p.tools).any(|t| {
            t.name == name && matches!(t.host, Host::Workflow { .. }) && t.accept(raw).is_some()
        })
    })
}

fn declare(
    provider: &str,
    revision: &str,
    t: RawTool,
    names: &mut HashSet<String>,
    registry: &broker::Registry,
    portable: bool,
) -> Result<Declared> {
    let schema = validate_tool(provider, &t, names)?;
    let name = t.name;
    let mut capabilities = t.capabilities;
    capabilities.sort();
    let declared = match t.access.as_str() {
        "read" => false,
        "write" => true,
        _ => bail!("{name} access mode"),
    };
    ensure!(!t.minutes_command || !declared, "commands must be reads");
    let (host, writes) = if !portable
        && registry.get(provider).is_ok_and(|d| {
            matches!(
                d.credential,
                broker::manifest::Credential::HostAuthorization { .. }
            )
        }) {
        let d = registry.get(provider)?;
        let mut lookup = None;
        let mut read = false;
        let mut write = false;
        for (id, op) in &d.operations {
            if let Some(l) = &op.lookup {
                ensure!(
                    (l.tool == name) == (id == &t.operation),
                    "reserved standalone lookup"
                );
                if l.tool == name {
                    lookup = Some(l.argument.clone())
                }
            }
            if op
                .steps
                .get(&t.operation)
                .is_some_and(|positions| positions.contains(&0))
            {
                match op.access {
                    broker::manifest::Access::Read => read = true,
                    broker::manifest::Access::Write => write = true,
                }
            }
        }
        ensure!(
            read && (!write || declared) && write == t.preview.is_some(),
            "incompatible workflow"
        );
        if let Some(field) = &lookup {
            ensure!(
                !declared && !write && t.example.get(field).is_some_and(Value::is_string),
                "invalid lookup"
            );
        }
        let broker::manifest::Credential::HostAuthorization { resource, .. } = &d.credential else {
            unreachable!()
        };
        (
            Host::Workflow {
                access: if write {
                    crate::Access::Write
                } else {
                    crate::Access::Read
                },
                resource: resource.clone(),
                output: schema::Shape::compile(&t.output.context("missing workflow output")?)?,
                preview: t.preview.as_ref().map(schema::Shape::compile).transpose()?,
            },
            declared,
        )
    }
    // No provider-specific Rust: the plugin's reviewed bundle runs it.
    // The manifest's access mode decides confirmation, and every result
    // must match the declared output schema.
    else {
        let source = if portable {
            None
        } else {
            Some(
                bundle(provider)
                    .with_context(|| format!("{name} has no host binding or plugin bundle"))?,
            )
        };
        let output = t
            .output
            .as_ref()
            .with_context(|| format!("{name} needs an output schema"))
            .and_then(schema::Shape::compile)
            .with_context(|| format!("{name} output schema"))?;
        (Host::Generic { source, output }, declared)
    };
    Ok(Declared {
        provider: provider.to_owned(),
        name,
        operation: t.operation,
        revision: revision.to_owned(),
        description: t.description,
        parameters: t.parameters,
        schema,
        host,
        writes,
        minutes_command: t.minutes_command,
        capabilities,
    })
}

/// The plugin tools offered in one run, and the guidance that goes with them.
#[derive(Default)]
pub(crate) struct Offer {
    imports: imports::Run,
    skills: skills::Run,
    custom_skills: crate::custom_skills::Run,
    remote: Mutex<HashMap<String, Arc<remote::Route>>>,
    remote_selected: Mutex<HashMap<String, f64>>,
    native: Mutex<HashMap<String, Arc<native::Native>>>,
    native_used: std::sync::atomic::AtomicBool,
    native_activity: Mutex<native::Activity>,
    #[cfg(test)]
    catalog: Option<Arc<Catalog>>,
    tools: Vec<Declared>,
    guidance: String,
}

impl Offer {
    pub(crate) async fn add_custom_skills(
        &mut self,
        app: &crate::App,
        channel: &str,
    ) -> anyhow::Result<()> {
        let run = crate::custom_skills::Run::load(app, channel).await?;
        let text = run.guidance();
        if !text.is_empty() {
            self.guidance.push_str(&text);
        }
        self.custom_skills = run;
        Ok(())
    }

    pub(in crate::agent) async fn check_custom_skills(
        &self,
        dispatch: &Dispatch,
    ) -> Result<(), Failure> {
        let Dispatch::Host(ctx) = dispatch else {
            return Ok(());
        };
        self.custom_skills.check_loaded(&ctx.scope.0).await
    }

    fn custom_skill_loader(self: &Arc<Self>, dispatch: Dispatch) -> Option<DynamicTool> {
        if self.custom_skills.is_empty() || !matches!(dispatch, Dispatch::Host(_)) {
            return None;
        }
        let offer = self.clone();
        Some(
            DynamicTool::new(
                ToolName::new(crate::custom_skills::TOOL_NAME).unwrap(),
                "Load an enabled workspace or channel custom skill by name or id, or search available custom skills with query and optional page (starting at 1). Empty query lists them. Never unlocks tools.",
                crate::custom_skills::selection_schema(),
                move |args| {
                    let offer = offer.clone();
                    let dispatch = dispatch.clone();
                    Box::pin(async move {
                        let Dispatch::Host(ctx) = &dispatch else {
                            return Err(ToolExecutionError::from_error(Failure::Revoked));
                        };
                        offer
                            .custom_skills
                            .execute(&ctx.scope.0, args)
                            .await
                            .map(ToolOutput::text)
                            .inspect_err(|error| {
                                let _ = dispatch.failure().set(*error);
                            })
                            .map_err(ToolExecutionError::from_error)
                    })
                },
            )
            .with_annotations(ToolAnnotations {
                read_only_hint: Some(true),
                ..Default::default()
            }),
        )
    }

    // Only resolve names against this run's approved tool set. The remote
    // service's display name, arguments and response never enter the metrics.
    pub(super) fn activity_binding(&self, name: &str) -> Option<(String, bool)> {
        if let Some(tool) = self.get(name) {
            return Some((tool.provider.clone(), tool.writes));
        }
        if let Some(tool) = self.native.lock().ok()?.get(name) {
            return Some((format!("mcp:{}", tool.scope.connection), tool.write));
        }
        if let Some(route) = self.remote.lock().ok()?.get(name) {
            return Some((route.plugin.clone(), false));
        }
        None
    }

    fn get(&self, name: &str) -> Option<&Declared> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// Provider notes for the system prompt. Empty when no plugin tool is offered.
    pub(crate) fn guidance(&self) -> &str {
        &self.guidance
    }

    /// Batch validation before Rig runs any call. Offered plugin tools use
    /// their schema and binding. A declared tool this channel was not offered
    /// is never valid. Only host tools can bypass manifest lookup.
    pub(super) fn dispatcher(&self, name: &str, raw: &str) -> Option<Invocation> {
        match self.resolve(name, raw)? {
            Call::Plugin(c) if c.writes => Some(c),
            _ => None,
        }
    }
    pub(super) fn validate(&self, name: &str, raw: &str) -> Option<Effect> {
        if let Some(effect) = self.native_effect(name, raw) {
            return Some(effect);
        }
        if name == remote::SEARCH {
            return remote::search_effect(raw);
        }
        if name == imports::NAME {
            return self.import_effect(raw);
        }
        if name == crate::custom_skills::TOOL_NAME {
            return self
                .custom_skills
                .valid(raw)
                .then_some(Effect::BoundedLocal(crate::limits::UNBOUNDED));
        }
        if name == skills::NAME {
            return self
                .skills
                .valid(raw)
                .then_some(Effect::BoundedLocal(crate::limits::UNBOUNDED));
        }
        if let Some(call) = self.resolve(name, raw) {
            return Some(if call.confirms() {
                Effect::Draft
            } else {
                Effect::Read
            });
        }
        if super::sandbox::valid(name, raw) {
            return Some(Effect::BoundedLocal(super::sandbox::max_calls(name)));
        }
        if super::ask::valid(name, raw) || super::reply::valid(name, raw) {
            return Some(Effect::BoundedLocal(crate::limits::UNBOUNDED));
        }
        if super::implementer::valid(name, raw) {
            return Some(Effect::BoundedLocal(super::implementer::max_calls(name)));
        }
        if !extra::host_owned(name) || !raw.trim_start().starts_with('{') {
            return None;
        }
        Some(match extra::parse(name, raw)? {
            Action::MemorySearch(_) | Action::SessionSearch(_) | Action::SessionRead(_) => {
                Effect::Read
            }
            // Deduplicate unchanged reviews like other local operations.
            Action::Council(_) => Effect::Local,
            Action::Wait(_) => Effect::BoundedLocal(crate::limits::UNBOUNDED),
            Action::React(_) => Effect::BoundedLocal(extra::REACTIONS),
            Action::File(_) => Effect::BoundedLocal(crate::files::MAX_WRITES),
            // The host makes one request per message and answers a second
            // call with data, so a repeated call never fails the run.
            Action::Image(_) => Effect::Image,
            action if action.preview() => Effect::Draft,
            action if action.provider() == "local" => Effect::Local,
            _ => Effect::Read,
        })
    }

    #[cfg(test)]
    pub(crate) fn valid(&self, name: &str, raw: &str) -> bool {
        self.validate(name, raw).is_some()
    }

    /// The advertised names, in registration order.
    #[cfg(test)]
    pub(super) fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name.as_str()).collect()
    }

    /// Register every offered tool with Rig through one dispatcher.
    pub(super) fn register(
        self: &Arc<Self>,
        builder: rig_agent::AgentBuilder,
        dispatch: Dispatch,
    ) -> rig_agent::AgentBuilder {
        let declared = self.declared_definitions(dispatch.clone());
        if matches!(dispatch, Dispatch::Probe(_)) {
            return builder.dynamic_tools(declared);
        }
        let mut retrieved = self.native_definitions(&dispatch);
        for tool in declared {
            retrieved.add_dynamic_tool(tool);
        }
        builder
            .dynamic_tools(self.host_definitions(dispatch))
            .retrieved_tools(remote::ACTIVE_LIMIT, remote::Index(self.clone()), retrieved)
    }

    fn host_definitions(self: &Arc<Self>, dispatch: Dispatch) -> Vec<DynamicTool> {
        let loader = self.has_guides().then(|| self.loader(dispatch.clone()));
        let imported = self.import_loader(dispatch.clone());
        let custom = self.custom_skill_loader(dispatch.clone());
        loader
            .into_iter()
            .chain(imported)
            .chain(custom)
            .chain([self.remote_search(dispatch)])
            .collect()
    }

    fn declared_definitions(self: &Arc<Self>, dispatch: Dispatch) -> Vec<DynamicTool> {
        self.tools
            .iter()
            .filter_map(|t| {
                let name = ToolName::new(t.name.clone()).ok()?;
                let offer = self.clone();
                let dispatch = dispatch.clone();
                let tool = t.name.clone();
                Some(
                    DynamicTool::new(
                        name,
                        t.description.clone(),
                        t.parameters.clone(),
                        move |args| {
                            let offer = offer.clone();
                            let dispatch = dispatch.clone();
                            let tool = tool.clone();
                            Box::pin(async move {
                                offer
                                    .call(&dispatch, &tool, &args)
                                    .await
                                    .map_err(ToolExecutionError::from_error)
                            })
                        },
                    )
                    .with_annotations(ToolAnnotations {
                        read_only_hint: Some(!t.writes),
                        ..Default::default()
                    }),
                )
            })
            .collect()
    }

    /// The single dispatcher for plugin tools. It rechecks the arguments and
    /// the live channel scope, then runs the bound host operation.
    async fn call(
        &self,
        dispatch: &Dispatch,
        name: &str,
        args: &Value,
    ) -> Result<ToolOutput, Failure> {
        let fail = |e: Failure| {
            let _ = dispatch.failure().set(e);
            e
        };
        if dispatch.failure().get().is_some() {
            return Err(Failure::Model);
        }
        self.check_imports(dispatch).await.map_err(fail)?;
        let tool = self.get(name).ok_or_else(|| fail(Failure::Model))?;
        if self.imported_used() && tool.writes {
            return Err(fail(Failure::Revoked));
        }
        let denied = |reason: &'static str| {
            tracing::warn!(
                event = "tool.denied",
                tool = tool.name.as_str(),
                provider = tool.provider.as_str(),
                reason,
                "tool call denied"
            );
        };
        let call = tool.accept(&args.to_string()).ok_or_else(|| {
            denied("invalid_arguments");
            fail(Failure::Model)
        })?;
        let live = dispatch.live().await.map_err(|e| {
            denied("scope_changed");
            fail(e)
        })?;
        if live.as_ref().is_some_and(|w| !self.still_granted(tool, w)) {
            denied("gate_revoked");
            return Err(fail(Failure::Revoked));
        }
        let mut call = call;
        if let Call::Plugin(invocation) = &mut call {
            invocation.connection = live
                .as_ref()
                .and_then(|w| tool.grant(w))
                .map(|g| g.connection.clone());
        }
        dispatch
            .run(self, &tool.provider, call, live.as_ref())
            .await
    }
}

/// Where a validated plugin call runs. Production uses the run's [`Context`],
/// so plugin and legacy tools share notes, drafts, budgets and failure state.
#[derive(Clone)]
pub(super) enum Dispatch {
    Host(Context),
    /// A model check without a channel. Only the synthetic lookup runs.
    Probe(Arc<super::probe::Recent>),
    #[cfg(test)]
    Fake(Arc<fake::Host>),
}

impl Dispatch {
    pub(super) fn mark_failure(&self, error: Failure) {
        let _ = self.failure().set(error);
    }

    fn failure(&self) -> &OnceLock<Failure> {
        match self {
            Self::Host(ctx) => &ctx.failure,
            Self::Probe(recent) => &recent.failure,
            #[cfg(test)]
            Self::Fake(host) => &host.failure,
        }
    }

    /// The channel's current scope. A probe has no channel.
    async fn live(&self) -> Result<Option<Workspace>, Failure> {
        match self {
            Self::Host(ctx) => {
                let (app, job) = &*ctx.scope;
                queue::live_workspace(app, job)
                    .await
                    .map(Some)
                    .map_err(|_| Failure::Revoked)
            }
            Self::Probe(_) => Ok(None),
            #[cfg(test)]
            Self::Fake(host) => Ok(Some(host.workspace.lock().unwrap().clone())),
        }
    }

    async fn run(
        &self,
        offer: &Offer,
        provider: &str,
        call: Call,
        live: Option<&Workspace>,
    ) -> Result<ToolOutput, Failure> {
        let _ = (offer, provider, live);
        match self {
            Self::Host(ctx) => match call {
                // The worker verifies the invocation again against the
                // build's catalog and the live scope before it runs.
                Call::Plugin(invocation) => ctx.invoke(Action::Plugin(invocation)).await,
                Call::Recent(_) => Err(Failure::Model),
            },
            Self::Probe(recent) => match call {
                Call::Recent(minutes) => recent.read(minutes).await.map(ToolOutput::text),
                _ => {
                    let _ = recent.failure.set(Failure::Model);
                    Err(Failure::Model)
                }
            },
            #[cfg(test)]
            Self::Fake(host) => {
                let label = match &call {
                    Call::Plugin(i) => serde_json::to_string(i).unwrap(),
                    Call::Recent(minutes) => format!("{provider}:recent:{minutes}"),
                };
                host.calls.lock().unwrap().push(label);
                // Generic calls really run the fixture bundle in QuickJS.
                if let (Call::Plugin(i), Some(catalog)) = (call, &offer.catalog) {
                    let live = live.ok_or(Failure::Revoked)?;
                    if catalog.registry.get(&i.plugin).is_ok() {
                        catalog.verify_http(&i, live, None)?;
                        return Ok(ToolOutput::text("{}"));
                    }
                    let summary = catalog.execute(&i, live, None).await?;
                    return Ok(ToolOutput::text(summary.data.to_string()));
                }
                Ok(ToolOutput::text("{}"))
            }
        }
    }
}

/// The input schema of a hosted MCP tool in the subset Hoot checks, or
/// nothing when it cannot be expressed there.
fn native_tool_schema(raw: &Value, preserve: bool) -> Option<Value> {
    let mut fields = raw.as_object()?.clone();
    // Remove only a recognized root dialect annotation. The reviewed
    // fingerprint remains bound to original, unmodified server metadata.
    if let Some(spec) = fields.remove("$schema")
        && !matches!(
            spec.as_str(),
            Some(
                "http://json-schema.org/draft-07/schema#"
                    | "https://json-schema.org/draft-07/schema#"
                    | "https://json-schema.org/draft/2020-12/schema"
                    | "https://json-schema.org/draft/2019-09/schema"
            )
        )
    {
        return None;
    }
    crate::broker::mcp::routing::headers(raw, &Value::Null).ok()?;
    simplify(&mut fields, 0, true, preserve);
    Some(Value::Object(fields))
}

/// Rewrite what servers commonly send into the subset [`schema::Shape`]
/// knows. This only drops notes and value rules that the server enforces
/// itself. It never admits an argument the server did not declare.
fn simplify(
    spec: &mut serde_json::Map<String, Value>,
    depth: usize,
    routing: bool,
    preserve: bool,
) {
    if depth > 8 {
        return;
    }
    // An optional value: `anyOf: [T, null]`.
    for key in ["anyOf", "oneOf"] {
        if spec.contains_key("type") {
            break;
        }
        let Some(Value::Array(options)) = spec.get(key) else {
            continue;
        };
        let null = |option: &&Value| option["type"] == "null";
        if let [Value::Object(inner)] = options
            .iter()
            .filter(|o| !null(o))
            .collect::<Vec<_>>()
            .as_slice()
        {
            let mut inner = inner.clone();
            if options.iter().any(|o| null(&o))
                && let Some(kind) = inner.get("type").and_then(Value::as_str)
            {
                inner.insert("type".into(), json!([kind, "null"]));
            }
            spec.remove(key);
            for (name, value) in inner {
                spec.entry(name).or_insert(value);
            }
        }
    }
    if routing && depth > 0 {
        spec.remove("x-mcp-header");
    }
    for keyword in ["oneOf", "anyOf"] {
        if let Some(Value::Array(variants)) = spec.get_mut(keyword) {
            for variant in variants.iter_mut().filter_map(Value::as_object_mut) {
                simplify(variant, depth + 1, false, preserve);
            }
        }
    }
    if let Some(value) = spec.remove("const") {
        spec.insert("enum".into(), json!([value]));
    }
    if let Some(Value::Array(choices)) = spec.get("enum") {
        // A null choice only repeats that the value is optional.
        let text: Vec<Value> = choices.iter().filter(|c| !c.is_null()).cloned().collect();
        if !text.is_empty() && text.iter().all(Value::is_string) {
            spec.entry("type").or_insert_with(|| json!("string"));
            if !preserve {
                spec.insert("enum".into(), Value::Array(text));
            }
        } else if !preserve && spec.contains_key("type") {
            spec.remove("enum");
        }
    }
    for note in [
        "title",
        "default",
        "examples",
        "example",
        "format",
        "pattern",
        "deprecated",
        "readOnly",
        "writeOnly",
        "$comment",
        "multipleOf",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "uniqueItems",
        "minProperties",
        "maxProperties",
        "contentEncoding",
        "contentMediaType",
    ] {
        if !preserve
            || matches!(
                note,
                "title"
                    | "examples"
                    | "example"
                    | "deprecated"
                    | "readOnly"
                    | "writeOnly"
                    | "$comment"
                    | "contentEncoding"
                    | "contentMediaType"
            )
        {
            spec.remove(note);
        }
    }
    let is = |spec: &serde_json::Map<String, Value>, kind: &str| match spec.get("type") {
        Some(Value::String(t)) => t == kind,
        Some(Value::Array(types)) => types.iter().any(|t| t == kind),
        _ => false,
    };
    if is(spec, "object") {
        spec.entry("properties").or_insert_with(|| json!({}));
        // Omitting additionalProperties does not make undeclared arguments
        // necessary. Restrict the call to the names the server declared.
        // A free-form object without any declared name stays unsupported.
        let open = spec.get("additionalProperties") == Some(&Value::Bool(true));
        let named = spec["properties"]
            .as_object()
            .is_some_and(|p| !p.is_empty());
        if !spec.contains_key("additionalProperties") || (open && named) {
            spec.insert("additionalProperties".into(), Value::Bool(false));
        }
        if let Some(Value::Object(properties)) = spec.get_mut("properties") {
            for field in properties.values_mut().filter_map(Value::as_object_mut) {
                simplify(field, depth + 1, routing, preserve);
            }
        }
    }
    if is(spec, "array") {
        let most = spec.get("maxItems").and_then(Value::as_u64);
        spec.insert("maxItems".into(), json!(most.unwrap_or(1000).min(1000)));
        if let Some(Value::Object(items)) = spec.get_mut("items") {
            simplify(items, depth + 1, false, preserve);
        }
    }
}

/// Whether Hoot can offer a hosted tool with this input schema.
pub(crate) fn native_tool_usable(schema: &Value) -> bool {
    native_input::NativeInput::compile(schema).is_some()
}

pub(crate) fn native_tool_portable(schema: &Value) -> bool {
    native_input::NativeInput::portable(schema).is_some()
}

pub(crate) fn valid_native_tool_args(schema: &Value, args: &Value) -> bool {
    native_input::NativeInput::compile(schema).is_some_and(|(_, input)| input.check(args))
}

mod schema {
    use anyhow::{Context as _, Result, bail, ensure};
    use serde_json::{Map, Value};

    #[derive(Clone)]
    enum Kind {
        String {
            min: Option<usize>,
            max: Option<usize>,
            max_bytes: Option<usize>,
            pattern: Option<String>,
            choices: Option<Vec<String>>,
        },
        Integer {
            min: Option<i64>,
            max: Option<i64>,
        },
        Number {
            min: Option<f64>,
            max: Option<f64>,
        },
        Boolean,
        Array {
            items: Box<Kind>,
            min: Option<usize>,
            max: usize,
        },
        Object(Box<Object>),
    }

    #[derive(Clone)]
    pub(super) struct Object {
        fields: Vec<(String, Kind)>,
        required: Vec<String>,
    }

    fn only(map: &Map<String, Value>, allowed: &[&str]) -> Result<()> {
        if let Some(key) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
            bail!("unsupported keyword {key}");
        }
        Ok(())
    }

    fn size(v: Option<&Value>) -> Result<Option<usize>> {
        v.map(|v| v.as_u64().map(|n| n as usize).context("invalid length"))
            .transpose()
    }

    fn field_at(spec: &Value, depth: usize, require_description: bool) -> Result<Kind> {
        ensure!(depth <= 4, "schema too deep");
        let spec = spec.as_object().context("field must be an object")?;
        ensure!(
            !require_description || spec.get("description").is_some_and(Value::is_string),
            "undescribed field"
        );
        Ok(match spec.get("type").and_then(Value::as_str) {
            Some("string") => {
                only(
                    spec,
                    &[
                        "type",
                        "description",
                        "minLength",
                        "maxLength",
                        "x-maxUtf8Bytes",
                        "pattern",
                        "enum",
                    ],
                )?;
                let pattern = spec
                    .get("pattern")
                    .map(|p| p.as_str().map(str::to_owned).context("invalid pattern"))
                    .transpose()?;
                if let Some(p) = &pattern {
                    ensure!(crate::plugins::patterns(&[(p, None)]), "invalid pattern");
                }
                let choices = spec
                    .get("enum")
                    .map(|e| {
                        e.as_array()
                            .filter(|a| !a.is_empty())
                            .and_then(|a| a.iter().map(|v| v.as_str().map(str::to_owned)).collect())
                            .context("invalid enum")
                    })
                    .transpose()?;
                Kind::String {
                    min: size(spec.get("minLength"))?,
                    max: size(spec.get("maxLength"))?,
                    max_bytes: size(spec.get("x-maxUtf8Bytes"))?,
                    pattern,
                    choices,
                }
            }
            Some("integer") => {
                only(spec, &["type", "description", "minimum", "maximum"])?;
                let bound = |k| {
                    spec.get(k)
                        .map(|v: &Value| v.as_i64().context("invalid bound"))
                        .transpose()
                };
                Kind::Integer {
                    min: bound("minimum")?,
                    max: bound("maximum")?,
                }
            }
            Some("number") => {
                only(spec, &["type", "description", "minimum", "maximum"])?;
                let bound = |k| {
                    spec.get(k)
                        .map(|v: &Value| v.as_f64().context("invalid bound"))
                        .transpose()
                };
                Kind::Number {
                    min: bound("minimum")?,
                    max: bound("maximum")?,
                }
            }
            Some("boolean") => {
                only(spec, &["type", "description"])?;
                Kind::Boolean
            }
            Some("array") => {
                only(
                    spec,
                    &["type", "description", "items", "minItems", "maxItems"],
                )?;
                let max = size(spec.get("maxItems"))?.context("arrays need maxItems")?;
                ensure!(max <= 1000, "array too long");
                Kind::Array {
                    items: Box::new(field_at(
                        spec.get("items").context("missing items")?,
                        depth + 1,
                        false,
                    )?),
                    min: size(spec.get("minItems"))?,
                    max,
                }
            }
            Some("object") => Kind::Object(Box::new(parse_object_value(spec, false, depth + 1)?)),
            _ => bail!("unsupported field type"),
        })
    }

    fn field(spec: &Value) -> Result<Kind> {
        field_at(spec, 0, true)
    }

    fn parse_object_value(spec: &Map<String, Value>, root: bool, depth: usize) -> Result<Object> {
        ensure!(depth <= 4, "schema too deep");
        let allowed: &[&str] = if root {
            &[
                "type",
                "properties",
                "required",
                "additionalProperties",
                "examples",
            ]
        } else {
            &[
                "type",
                "description",
                "properties",
                "required",
                "additionalProperties",
            ]
        };
        only(spec, allowed)?;
        ensure!(
            spec.get("type") == Some(&Value::from("object")),
            "schema must describe an object"
        );
        ensure!(
            spec.get("additionalProperties") == Some(&Value::Bool(false)),
            "schema must be strict"
        );
        let properties = spec
            .get("properties")
            .and_then(Value::as_object)
            .context("missing properties")?;
        ensure!(properties.len() <= 24, "too many fields");
        let fields = properties
            .iter()
            .map(|(name, spec)| {
                Ok((
                    name.clone(),
                    field_at(spec, depth, true).with_context(|| name.clone())?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let required: Vec<String> = match spec.get("required") {
            None => Vec::new(),
            Some(r) => serde_json::from_value(r.clone()).context("invalid required list")?,
        };
        ensure!(
            required.iter().all(|r| properties.contains_key(r)),
            "required field is not declared"
        );
        Ok(Object { fields, required })
    }

    fn parse_object(schema: &Value, root: bool, depth: usize) -> Result<Object> {
        let spec = schema.as_object().context("schema must be an object")?;
        parse_object_value(spec, root, depth)
    }

    impl Object {
        pub(super) fn compile(schema: &Value) -> Result<Self> {
            parse_object(schema, true, 0)
        }

        /// Whether `value` satisfies the schema. Patterns run together in one
        /// bounded QuickJS heap after every cheaper check passes.
        pub(super) fn check(&self, value: &Value) -> bool {
            let mut patterns = Vec::new();
            if !object_matches(self, value, &mut patterns) {
                return false;
            }
            let checks: Vec<(&str, Option<&str>)> = patterns
                .iter()
                .map(|(p, s)| (p.as_str(), Some(s.as_str())))
                .collect();
            crate::plugins::patterns(&checks)
        }
    }

    fn object_matches(obj: &Object, value: &Value, patterns: &mut Vec<(String, String)>) -> bool {
        let Some(args) = value.as_object() else {
            return false;
        };
        if !obj.required.iter().all(|r| args.contains_key(r)) {
            return false;
        }
        for (key, v) in args {
            let Some((_, kind)) = obj.fields.iter().find(|(name, _)| name == key) else {
                return false;
            };
            if !kind_matches(kind, v, patterns) {
                return false;
            }
        }
        true
    }

    fn kind_matches(kind: &Kind, value: &Value, patterns: &mut Vec<(String, String)>) -> bool {
        match kind {
            Kind::Array { items, min, max } => value.as_array().is_some_and(|items_value| {
                (min.unwrap_or(0)..=*max).contains(&items_value.len())
                    && items_value.iter().all(|v| kind_matches(items, v, patterns))
            }),
            Kind::Object(obj) => object_matches(obj, value, patterns),
            _ => {
                if let (
                    Kind::String {
                        pattern: Some(p), ..
                    },
                    Some(s),
                ) = (kind, value.as_str())
                {
                    patterns.push((p.clone(), s.to_owned()));
                }
                scalar(kind, value)
            }
        }
    }

    /// A result schema: the subset `packages/sdk/tools.ts` emits for `output`.
    /// Objects are strict and arrays bounded, so a plugin cannot pass extra
    /// or unbounded data to the model.
    #[derive(Clone)]
    pub(super) struct Shape {
        kind: Node,
        nullable: bool,
    }

    #[derive(Clone)]
    enum Node {
        AnyOf(Vec<Shape>),
        OneOf(Vec<Shape>),
        Object {
            fields: Vec<(String, Shape)>,
            required: Vec<String>,
        },
        Array {
            items: Box<Shape>,
            min: usize,
            max: usize,
        },
        Scalar(Kind),
    }

    impl Shape {
        pub(super) fn compile(schema: &Value) -> Result<Self> {
            Self::strict_object(schema, false)
        }

        pub(super) fn compile_native(schema: &Value) -> Result<Self> {
            Self::strict_object(schema, true)
        }

        fn strict_object(schema: &Value, native: bool) -> Result<Self> {
            let shape = Self::node(schema, 0, native)?;
            ensure!(
                matches!(shape.kind, Node::Object { .. }) && !shape.nullable,
                "output must be an object"
            );
            Ok(shape)
        }

        fn node(schema: &Value, depth: usize, native: bool) -> Result<Self> {
            ensure!(depth <= 6, "output schema too deep");
            let spec = schema.as_object().context("schema must be an object")?;
            if native
                && let Some((key, variants)) = ["oneOf", "anyOf"]
                    .into_iter()
                    .find_map(|key| spec.get(key).map(|variants| (key, variants)))
            {
                only(spec, &[key, "description"])?;
                let variants = variants
                    .as_array()
                    .filter(|v| (2..=8).contains(&v.len()))
                    .context("MCP schema union requires between two and eight branches")?;
                let shapes = variants
                    .iter()
                    .map(|variant| Self::node(variant, depth + 1, native))
                    .collect::<Result<Vec<_>>>()?;
                let kind = if key == "oneOf" {
                    Node::OneOf(shapes)
                } else {
                    Node::AnyOf(shapes)
                };
                return Ok(Self {
                    kind,
                    nullable: false,
                });
            }
            let (kind, nullable) = match spec.get("type") {
                Some(Value::String(t)) => (t.as_str(), false),
                Some(Value::Array(types)) => {
                    let names: Vec<&str> = types.iter().filter_map(Value::as_str).collect();
                    match names.as_slice() {
                        [t, "null"] | ["null", t] if *t != "null" && types.len() == 2 => (*t, true),
                        kinds
                            if native
                                && (2..=4).contains(&kinds.len())
                                && kinds.len() == types.len()
                                && kinds.iter().all(|kind| {
                                    matches!(*kind, "string" | "number" | "integer" | "boolean")
                                }) =>
                        {
                            let mut scalar = spec.clone();
                            let shapes = kinds
                                .iter()
                                .map(|kind| {
                                    scalar.insert("type".into(), Value::from(*kind));
                                    Self::node(&Value::Object(scalar.clone()), depth, native)
                                })
                                .collect::<Result<Vec<_>>>()?;
                            return Ok(Self {
                                kind: Node::AnyOf(shapes),
                                nullable: false,
                            });
                        }
                        _ => bail!("unsupported type list"),
                    }
                }
                _ => bail!("missing type"),
            };
            let node = match kind {
                "object" => {
                    only(
                        spec,
                        &[
                            "type",
                            "properties",
                            "required",
                            "additionalProperties",
                            "description",
                        ],
                    )?;
                    ensure!(
                        spec.get("additionalProperties") == Some(&Value::Bool(false)),
                        "objects must be strict"
                    );
                    let properties = spec
                        .get("properties")
                        .and_then(Value::as_object)
                        .context("missing properties")?;
                    ensure!(properties.len() <= 32, "too many fields");
                    let fields = properties
                        .iter()
                        .map(|(k, v)| Ok((k.clone(), Self::node(v, depth + 1, native)?)))
                        .collect::<Result<Vec<_>>>()?;
                    let required: Vec<String> = match spec.get("required") {
                        None => Vec::new(),
                        Some(r) => serde_json::from_value(r.clone()).context("invalid required")?,
                    };
                    ensure!(
                        required.iter().all(|r| properties.contains_key(r)),
                        "required field is not declared"
                    );
                    Node::Object { fields, required }
                }
                "array" => {
                    only(
                        spec,
                        &["type", "items", "minItems", "maxItems", "description"],
                    )?;
                    let max = size(spec.get("maxItems"))?.context("arrays need maxItems")?;
                    ensure!(max <= 1000, "array too long");
                    Node::Array {
                        items: Box::new(Self::node(
                            spec.get("items").context("missing items")?,
                            depth + 1,
                            native,
                        )?),
                        min: size(spec.get("minItems"))?.unwrap_or(0),
                        max,
                    }
                }
                "string" | "integer" | "number" | "boolean" => {
                    // Output strings are data, not model input, so patterns
                    // are not part of the subset.
                    let mut copy = spec.clone();
                    copy.insert("type".into(), Value::from(kind));
                    copy.entry("description").or_insert(Value::from(""));
                    ensure!(!copy.contains_key("pattern"), "unsupported keyword pattern");
                    Node::Scalar(field(&Value::Object(copy))?)
                }
                _ => bail!("unsupported output type"),
            };
            Ok(Self {
                kind: node,
                nullable,
            })
        }

        pub(super) fn reached_limit(&self, value: &Value) -> Option<usize> {
            match &self.kind {
                Node::Object { fields, .. } => fields
                    .iter()
                    .find_map(|(key, shape)| shape.reached_limit(&value[key])),
                Node::Array { items, .. } => value
                    .as_array()?
                    .iter()
                    .find_map(|item| items.reached_limit(item)),
                Node::Scalar(Kind::String {
                    max: Some(max),
                    min,
                    choices: None,
                    ..
                }) if *max > 0 && min != &Some(*max) => {
                    let text = value.as_str()?;
                    // A JS projection can slice UTF-16 units before Rust checks Unicode scalars.
                    (text.chars().count() == *max || text.encode_utf16().count() == *max)
                        .then_some(*max)
                }
                _ => None,
            }
        }

        pub(super) fn check(&self, value: &Value) -> bool {
            if value.is_null() {
                return self.nullable;
            }
            match &self.kind {
                Node::AnyOf(choices) => choices.iter().any(|shape| shape.check(value)),
                Node::OneOf(choices) => {
                    choices
                        .iter()
                        .filter(|shape| shape.check(value))
                        .take(2)
                        .count()
                        == 1
                }
                Node::Object { fields, required } => value.as_object().is_some_and(|o| {
                    required.iter().all(|r| o.contains_key(r))
                        && o.iter().all(|(k, v)| {
                            fields
                                .iter()
                                .find(|(name, _)| name == k)
                                .is_some_and(|(_, s)| s.check(v))
                        })
                }),
                Node::Array { items, min, max } => value.as_array().is_some_and(|a| {
                    (*min..=*max).contains(&a.len()) && a.iter().all(|v| items.check(v))
                }),
                Node::Scalar(kind) => scalar(kind, value),
            }
        }
    }

    /// Type and bounds of one scalar. Patterns are checked separately.
    fn scalar(kind: &Kind, v: &Value) -> bool {
        match kind {
            Kind::String {
                min,
                max,
                max_bytes,
                choices,
                ..
            } => v.as_str().is_some_and(|s| {
                let n = s.chars().count();
                min.is_none_or(|m| n >= m)
                    && max.is_none_or(|m| n <= m)
                    && max_bytes.is_none_or(|m| s.len() <= m)
                    && choices.as_ref().is_none_or(|c| c.iter().any(|c| c == s))
            }),
            Kind::Integer { min, max } => v
                .as_i64()
                .is_some_and(|n| min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)),
            Kind::Number { min, max } => v
                .as_f64()
                .is_some_and(|n| min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)),
            Kind::Boolean => v.is_boolean(),
            Kind::Array { .. } | Kind::Object(_) => false,
        }
    }
}

#[cfg(test)]
pub(super) mod fake {
    use super::*;
    use std::sync::Mutex;

    /// Records dispatched calls against a mutable live workspace.
    pub(in crate::agent) struct Host {
        pub workspace: Mutex<Workspace>,
        pub failure: OnceLock<Failure>,
        pub calls: Mutex<Vec<String>>,
    }

    impl Host {
        pub fn new(workspace: Workspace) -> Arc<Self> {
            Arc::new(Self {
                workspace: Mutex::new(workspace),
                failure: OnceLock::new(),
                calls: Mutex::default(),
            })
        }
    }

    impl Offer {
        pub(in crate::agent) fn tools(self: &Arc<Self>, host: &Arc<Host>) -> Vec<DynamicTool> {
            let dispatch = Dispatch::Fake(host.clone());
            let mut tools = self.declared_definitions(dispatch.clone());
            tools.extend(self.host_definitions(dispatch));
            tools
        }
    }
}

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
#[test]
fn nested_output_caps_detect_scalar_and_js_clipping() {
    let shape=schema::Shape::compile(&json!({"type":"object","additionalProperties":false,
        "properties":{"results":{"type":"array","maxItems":5,"items":{"type":"string","maxLength":6}}}})).unwrap();
    for (text, limit) in [("abc", None), ("123456", Some(6)), ("🦉🦉🦉", Some(6))] {
        let data = json!({"results":[text]});
        assert!(shape.check(&data));
        assert_eq!(shape.reached_limit(&data), limit);
    }
}
