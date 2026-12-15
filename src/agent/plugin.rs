//! SDK-declared plugin tools. `build.rs` compiles the reviewed `tools.json`
//! manifest into the binary, so every replica of a build offers tools from the
//! same immutable revision. Each declaration binds to a reviewed host operation
//! in `extra.rs`, `apps.rs` or `datadog.rs`. The manifest supplies names, prose and schemas
//! only. Gates, write confirmation, credentials, endpoints and policy stay in
//! Rust and are checked again at every invocation.
use std::collections::HashSet;

use anyhow::{Context as _, Result, bail, ensure};
use rig::{
    message::ToolName,
    tool::{DynamicTool, ToolExecutionError},
};
use sha2::{Digest, Sha256};

use super::{extra::Context, *};
use crate::{Workspace, queue, tools::Action};

pub(crate) const BUNDLED: &str = include_str!(concat!(env!("OUT_DIR"), "/tools.json"));
const VERSION: u64 = 1;
/// Providers whose operations have host bindings. Others are unsupported.
const PROVIDERS: [&str; 4] = ["datadog", "github", "linear", "sentry"];
const MAX_DESCRIPTION: usize = 1200;
const MAX_INSTRUCTIONS: usize = 1500;

/// What a validated call runs: a reviewed action or a standalone lookup.
pub(super) enum Call {
    Action(Action),
    Lookup(Option<String>),
}

impl Call {
    /// Whether a person must confirm the result before anything changes.
    fn confirms(&self) -> bool {
        matches!(self, Self::Action(a) if a.preview())
    }
}

/// A host operation a manifest tool may bind to. `parse` deserializes the raw
/// arguments with the host's own types and checks them with its own rules.
#[derive(Clone, Copy)]
pub(super) struct Binding {
    pub gate: &'static str,
    pub parse: fn(&str) -> Option<Call>,
}

fn binding(provider: &str, operation: &str) -> Option<Binding> {
    let key = format!("{provider}/{operation}");
    super::extra::binding(&key)
        .or_else(|| super::apps::binding(&key))
        .or_else(|| super::datadog::binding(&key))
}

/// Whether the host operation behind `provider/operation` accepts `raw`.
#[cfg(test)]
pub(super) fn host_accepts(key: &str, raw: &str) -> bool {
    let (provider, operation) = key.split_once('/').unwrap_or_default();
    raw.trim_start().starts_with('{')
        && binding(provider, operation).is_some_and(|b| (b.parse)(raw).is_some())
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLegacy {
    name: String,
    tool: String,
}

/// One declared tool after the host accepted its binding and schema.
#[derive(Clone)]
struct Declared {
    provider: String,
    name: String,
    description: String,
    parameters: Value,
    schema: schema::Object,
    binding: Binding,
    writes: bool,
    capabilities: Vec<String>,
}

impl Declared {
    /// The host gate of the binding and every declared capability must hold.
    /// A plugin can narrow access with capabilities but never widen it.
    fn enabled(&self, w: &Workspace) -> bool {
        super::extra::enabled(w, self.binding.gate)
            && self
                .capabilities
                .iter()
                .all(|c| super::extra::enabled(w, c))
    }

    /// Check raw model arguments against the declared schema, then the host
    /// types and rules. Both must pass. A write must still need confirmation.
    fn accept(&self, raw: &str) -> Option<Call> {
        if !raw.trim_start().starts_with('{') {
            return None;
        }
        let value: Value = serde_json::from_str(raw).ok()?;
        if !self.schema.check(&value) {
            return None;
        }
        (self.binding.parse)(raw).filter(|call| call.confirms() == self.writes)
    }
}

struct Provider {
    id: String,
    display_name: String,
    instructions: Option<String>,
    write_instructions: Option<String>,
    tools: Vec<Declared>,
}

/// The reviewed tool manifest loaded once per process.
pub(crate) struct Catalog {
    revision: String,
    providers: Vec<Provider>,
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
        Self::parse(BUNDLED)
    }

    /// Parse and verify a manifest. Any unknown binding, duplicate or
    /// conflicting declaration rejects the whole manifest, so replicas of one
    /// build either all offer the same tools or all refuse to start.
    pub(crate) fn parse(text: &str) -> Result<Self> {
        let raw: RawManifest = serde_json::from_str(text).context("invalid tool manifest")?;
        ensure!(raw.version == VERSION, "unsupported tool manifest version");
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        let mut legacy = HashSet::new();
        let mut providers = Vec::new();
        for p in raw.providers {
            ensure!(
                PROVIDERS.contains(&p.id.as_str()),
                "unsupported provider {}",
                p.id
            );
            ensure!(ids.insert(p.id.clone()), "duplicate provider {}", p.id);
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
                tools.push(declare(&p.id, t, &mut names)?);
            }
            ensure!(
                p.write_instructions.is_none() || tools.iter().any(|t| t.writes),
                "{} write instructions without a write tool",
                p.id
            );
            for l in p.legacy {
                ensure!(
                    tool_name(&l.name) && legacy.insert(l.name.clone()),
                    "legacy name {}",
                    l.name
                );
                ensure!(
                    tools.iter().any(|t| t.name == l.tool),
                    "legacy name {} maps to an unknown tool",
                    l.name
                );
            }
            providers.push(Provider {
                id: p.id,
                display_name: p.display_name,
                instructions: p.instructions,
                write_instructions: p.write_instructions,
                tools,
            });
        }
        if let Some(name) = legacy.iter().find(|n| names.contains(*n)) {
            bail!("legacy name {name} is still advertised");
        }
        providers.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self {
            revision: format!("{:x}", Sha256::digest(text.as_bytes())),
            providers,
        })
    }

    /// A digest of the manifest text, identical on every replica of a build.
    pub(crate) fn revision(&self) -> &str {
        &self.revision
    }

    /// Whether `provider` has migrated metadata. Its legacy tools are then never offered.
    pub(super) fn migrated(&self, provider: &str) -> bool {
        self.providers.iter().any(|p| p.id == provider)
    }

    /// The tools and guidance for one run, from the channel's live workspace.
    pub(super) fn offer(self: &Arc<Self>, w: &Workspace) -> Offer {
        let mut tools = Vec::new();
        let mut lines = Vec::new();
        for p in &self.providers {
            let enabled: Vec<_> = p.tools.iter().filter(|t| t.enabled(w)).cloned().collect();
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
            catalog: Some(self.clone()),
            tools,
            guidance,
        }
    }
}

fn declare(provider: &str, t: RawTool, names: &mut HashSet<String>) -> Result<Declared> {
    let name = t.name;
    ensure!(
        tool_name(&name) && name == format!("{provider}_{}", t.local_name),
        "tool name {name}"
    );
    ensure!(
        !super::extra::host_owned(&name) && name != super::sentry::SENTRY_TOOL,
        "{name} is a host-owned tool"
    );
    ensure!(names.insert(name.clone()), "duplicate tool {name}");
    let key = format!("{provider}/{}", t.operation);
    // A standalone lookup name keeps its meaning: only its own lookup may use it.
    ensure!(
        super::apps::STANDALONE
            .iter()
            .all(|(n, bound)| *n != name || *bound == key),
        "{name} is reserved for its standalone lookup"
    );
    let binding = binding(provider, &t.operation)
        .with_context(|| format!("{name} binds unknown operation {}", t.operation))?;
    ensure!(
        !t.capabilities.is_empty()
            && t.capabilities.len() <= 8
            && t.capabilities
                .iter()
                .all(|c| super::extra::GATES.contains(&c.as_str())),
        "{name} names an unknown capability"
    );
    ensure!(prose(&t.description, MAX_DESCRIPTION), "{name} description");
    let schema =
        schema::Object::compile(&t.parameters).with_context(|| format!("{name} schema"))?;
    let example = t.example.to_string();
    ensure!(
        t.example.is_object() && schema.check(&t.example),
        "{name} example does not match its schema"
    );
    let call = (binding.parse)(&example)
        .with_context(|| format!("{name} example fails host validation"))?;
    // The host decides whether an operation writes. A declaration that
    // disagrees, in either direction, is a conflict.
    let writes = call.confirms();
    ensure!(
        match t.access.as_str() {
            "read" => !writes,
            "write" => writes,
            _ => false,
        },
        "{name} access conflicts with its host operation"
    );
    Ok(Declared {
        provider: provider.to_owned(),
        name,
        description: t.description,
        parameters: t.parameters,
        schema,
        binding,
        writes,
        capabilities: t.capabilities,
    })
}

/// The plugin tools offered in one run, and the guidance that goes with them.
#[derive(Default)]
pub(crate) struct Offer {
    catalog: Option<Arc<Catalog>>,
    tools: Vec<Declared>,
    guidance: String,
}

impl Offer {
    fn get(&self, name: &str) -> Option<&Declared> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// Provider notes for the system prompt. Empty when no plugin tool is offered.
    pub(super) fn guidance(&self) -> &str {
        &self.guidance
    }

    pub(super) fn migrated(&self, provider: &str) -> bool {
        self.catalog.as_ref().is_some_and(|c| c.migrated(provider))
    }

    /// Batch validation before Rig runs any call. Offered plugin tools use
    /// their schema and binding. Every other name keeps the legacy check.
    pub(crate) fn valid(&self, name: &str, raw: &str) -> bool {
        match self.get(name) {
            Some(tool) => tool.accept(raw).is_some(),
            None => valid_arguments(name, raw),
        }
    }

    /// The advertised names, in registration order.
    #[cfg(test)]
    pub(super) fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name.as_str()).collect()
    }

    /// Register every offered tool with Rig through one dispatcher.
    pub(super) fn register(
        self: &Arc<Self>,
        mut builder: rig::AgentBuilder,
        dispatch: Dispatch,
    ) -> rig::AgentBuilder {
        for tool in self.definitions(dispatch) {
            builder = builder.dynamic_tool(tool);
        }
        builder
    }

    fn definitions(self: &Arc<Self>, dispatch: Dispatch) -> Vec<DynamicTool> {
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
        let tool = self.get(name).ok_or_else(|| fail(Failure::Model))?;
        let call = tool
            .accept(&args.to_string())
            .ok_or_else(|| fail(Failure::Model))?;
        let live = dispatch.live().await.map_err(fail)?;
        if !tool.enabled(&live) {
            return Err(fail(Failure::Revoked));
        }
        dispatch.run(&tool.provider, call, &live).await
    }
}

/// Where a validated plugin call runs. Production uses the run's [`Context`],
/// so plugin and legacy tools share notes, drafts, budgets and failure state.
#[derive(Clone)]
pub(super) enum Dispatch {
    Host(Context),
    #[cfg(test)]
    Fake(Arc<fake::Host>),
}

impl Dispatch {
    fn failure(&self) -> &OnceLock<Failure> {
        match self {
            Self::Host(ctx) => &ctx.failure,
            #[cfg(test)]
            Self::Fake(host) => &host.failure,
        }
    }

    async fn live(&self) -> Result<Workspace, Failure> {
        match self {
            Self::Host(ctx) => {
                let (app, job) = &*ctx.scope;
                queue::live_workspace(app, job)
                    .await
                    .map_err(|_| Failure::Revoked)
            }
            #[cfg(test)]
            Self::Fake(host) => Ok(host.workspace.lock().unwrap().clone()),
        }
    }

    async fn run(
        &self,
        provider: &str,
        call: Call,
        live: &Workspace,
    ) -> Result<ToolOutput, Failure> {
        match self {
            Self::Host(ctx) => match call {
                Call::Action(action) => ctx.invoke(action).await,
                Call::Lookup(id) => match super::apps::lookup(ctx, provider, live) {
                    Some(read) => read.execute(id.as_deref()).await,
                    None => {
                        let _ = ctx.failure.set(Failure::Model);
                        Err(Failure::Model)
                    }
                },
            },
            #[cfg(test)]
            Self::Fake(host) => {
                let label = match call {
                    Call::Action(a) => serde_json::to_string(&a).unwrap(),
                    Call::Lookup(id) => format!("{provider}:{id:?}"),
                };
                host.calls.lock().unwrap().push(label);
                Ok(ToolOutput::text("{}"))
            }
        }
    }
}

/// The JSON Schema subset Zod emits for strict tool inputs. Anything else is
/// rejected when the manifest loads, so the host enforces every keyword.
mod schema {
    use anyhow::{Context as _, Result, bail, ensure};
    use serde_json::{Map, Value};

    #[derive(Clone)]
    enum Kind {
        String {
            min: Option<usize>,
            max: Option<usize>,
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

    fn field(spec: &Value) -> Result<Kind> {
        let spec = spec.as_object().context("field must be an object")?;
        ensure!(
            spec.get("description").is_some_and(Value::is_string),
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
            _ => bail!("unsupported field type"),
        })
    }

    impl Object {
        pub(super) fn compile(schema: &Value) -> Result<Self> {
            let root = schema.as_object().context("schema must be an object")?;
            only(
                root,
                &[
                    "type",
                    "properties",
                    "required",
                    "additionalProperties",
                    "examples",
                ],
            )?;
            ensure!(
                root.get("type") == Some(&Value::from("object")),
                "schema must describe an object"
            );
            ensure!(
                root.get("additionalProperties") == Some(&Value::Bool(false)),
                "schema must be strict"
            );
            let properties = root
                .get("properties")
                .and_then(Value::as_object)
                .context("missing properties")?;
            ensure!(properties.len() <= 24, "too many fields");
            let fields = properties
                .iter()
                .map(|(name, spec)| Ok((name.clone(), field(spec).with_context(|| name.clone())?)))
                .collect::<Result<Vec<_>>>()?;
            let required: Vec<String> = match root.get("required") {
                None => Vec::new(),
                Some(r) => serde_json::from_value(r.clone()).context("invalid required list")?,
            };
            ensure!(
                required.iter().all(|r| properties.contains_key(r)),
                "required field is not declared"
            );
            Ok(Self { fields, required })
        }

        /// Whether `value` satisfies the schema. Patterns run together in one
        /// bounded QuickJS heap after every cheaper check passes.
        pub(super) fn check(&self, value: &Value) -> bool {
            let Some(args) = value.as_object() else {
                return false;
            };
            if !self.required.iter().all(|r| args.contains_key(r)) {
                return false;
            }
            let mut patterns = Vec::new();
            for (key, v) in args {
                let Some((_, kind)) = self.fields.iter().find(|(name, _)| name == key) else {
                    return false;
                };
                let ok = match kind {
                    Kind::String {
                        min,
                        max,
                        pattern,
                        choices,
                    } => v.as_str().is_some_and(|s| {
                        // JSON Schema lengths count code points.
                        let n = s.chars().count();
                        if let Some(p) = pattern {
                            patterns.push((p.as_str(), Some(s)));
                        }
                        min.is_none_or(|m| n >= m)
                            && max.is_none_or(|m| n <= m)
                            && choices.as_ref().is_none_or(|c| c.iter().any(|c| c == s))
                    }),
                    Kind::Integer { min, max } => v
                        .as_i64()
                        .is_some_and(|n| min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)),
                    Kind::Number { min, max } => v
                        .as_f64()
                        .is_some_and(|n| min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)),
                    Kind::Boolean => v.is_boolean(),
                };
                if !ok {
                    return false;
                }
            }
            crate::plugins::patterns(&patterns)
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
            self.definitions(Dispatch::Fake(host.clone()))
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
