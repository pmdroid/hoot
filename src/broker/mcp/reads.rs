//! A remote call is a read when the broker saw the same gateway and connection
//! list that tool in this run and either the server marks it read-only or an
//! administrator did. A server hint can also withdraw an administrator's mark.
use super::{catalog_review, tool_name};
use crate::tools::Invocation;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Trusted {
    endpoint: String,
    #[serde(default)]
    selectors: BTreeMap<String, String>, // dispatcher -> recommendation tool
    // Remote tools the operator reviewed as reads at this endpoint.
    #[serde(default)]
    reads: BTreeSet<String>,
}
pub(crate) type Policy = BTreeMap<String, Trusted>;
pub(crate) fn policy(raw: &str) -> anyhow::Result<Policy> {
    let entries: Policy = serde_json::from_str(raw)?;
    for entry in entries.values() {
        crate::broker::manifest::endpoint(&entry.endpoint)?;
        anyhow::ensure!(
            entry
                .selectors
                .iter()
                .all(|(d, s)| tool_name(d) && tool_name(s) && d != s)
                && entry.reads.iter().all(|name| tool_name(name)),
            "invalid MCP read policy"
        );
    }
    Ok(entries)
}
/// Whether the operator's policy lists `name` as a reviewed read at `endpoint`.
pub(crate) fn operator_read(policy: &Policy, plugin: &str, endpoint: &str, name: &str) -> bool {
    policy
        .get(plugin)
        .is_some_and(|t| t.endpoint == endpoint && t.reads.contains(name))
}

/// An administrator's current catalog approval for one plugin's shared
/// connection. Each read is pinned to the tool definition that was reviewed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Review {
    pub(crate) id: uuid::Uuid,
    pub(crate) endpoint: String,
    pub(crate) reads: BTreeMap<String, String>, // tool -> catalog_review::pin
}
pub(crate) type Reviews = BTreeMap<String, Review>;
pub(super) const MAX_PAGES: usize = 16;
const MAX_CATALOG_TOOLS: usize = 512;
const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_CURSOR_BYTES: usize = 2048;

#[derive(Default)]
struct Pages {
    tools: Vec<Value>,
    cursors: BTreeSet<String>,
    next: Option<String>,
    bytes: usize,
}

impl Pages {
    // Pagination state is in-memory only. Never expose a partial catalog as
    // complete or use it as authority for a dynamic call.
    fn append(&mut self, result: &Value) -> Option<bool> {
        let tools = result["tools"].as_array()?;
        let bytes = serde_json::to_vec(tools).ok()?.len();
        self.bytes = self.bytes.checked_add(bytes)?;
        if self.bytes > MAX_CATALOG_BYTES || self.tools.len() + tools.len() > MAX_CATALOG_TOOLS {
            return None;
        }
        self.next = match result.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let cursor = value.as_str()?;
                if cursor.is_empty()
                    || cursor.len() > MAX_CURSOR_BYTES
                    || self.cursors.len() + 1 >= MAX_PAGES
                    || !self.cursors.insert(cursor.to_owned())
                {
                    return None;
                }
                Some(cursor.to_owned())
            }
        };
        self.tools.extend(tools.iter().cloned());
        Some(self.next.is_none())
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Listing {
    #[serde(skip)]
    pages: Option<Pages>,
    #[serde(skip)]
    metadata: Option<Value>,
    #[serde(skip)]
    selection: Option<(String, String)>,
    // Encrypted with the suspended run only. Never put selection IDs in
    // the reusable discovery cache or the model's tool definitions.
    #[serde(default)]
    offers: Vec<Value>,
    #[serde(skip)]
    changed: bool,
    endpoint: String,
    connection: String,
    // The approval `direct` was checked against. A replaced or revoked
    // approval withdraws those reads until the catalog is listed again.
    #[serde(default)]
    review: Option<uuid::Uuid>,
    direct: BTreeSet<String>,
    /// Reads the server itself marks as read-only.
    #[serde(default)]
    hinted: BTreeSet<String>,
    /// Every listed tool and whether the server marks it as destructive.
    #[serde(default)]
    marks: BTreeMap<String, bool>,
    dispatchers: BTreeSet<String>,
    selectors: BTreeSet<String>,
    selected: BTreeSet<(String, String, String)>,
}
#[derive(Default)]
struct State {
    // Loaded from current approvals when a run starts. Never restored from
    // a suspended run, so a revoked approval cannot come back.
    reviews: Reviews,
    entries: BTreeMap<String, Listing>,
    recalled: BTreeMap<(String, String), bool>,
}
#[derive(Default, Clone)]
pub(crate) struct Reads(Arc<Mutex<State>>);

fn contradicted(item: &Value) -> bool {
    catalog_review::refuted(&item["annotations"])
        || item.get("read_only").is_some_and(|v| v != true)
}
fn listed_pin(item: &Value) -> String {
    catalog_review::pin(
        item["description"].as_str().unwrap_or_default(),
        &item["inputSchema"],
        item.get("outputSchema"),
        &item["annotations"],
    )
}
// Unique names that are reviewed and that no hint contradicts.
fn reads(tools: &Value, reviewed: impl Fn(&str, &Value) -> bool) -> BTreeSet<String> {
    let mut safe = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for item in tools.as_array().into_iter().flatten() {
        let Some(name) = item["name"]
            .as_str()
            .or_else(|| item["tool_name"].as_str())
            .filter(|s| tool_name(s))
        else {
            continue;
        };
        if !seen.insert(name) {
            safe.remove(name);
            continue;
        }
        if reviewed(name, item)
            && !contradicted(item)
            && item.get("tool_name").is_none_or(|v| v == name)
        {
            safe.insert(name.to_owned());
        }
    }
    safe
}
fn marks(tools: &Value) -> impl Iterator<Item = (String, bool)> + '_ {
    tools.as_array().into_iter().flatten().filter_map(|item| {
        let name = item["tool_name"].as_str().or(item["name"].as_str())?;
        let destructive = catalog_review::hint(&item["annotations"]) == "destructive";
        Some((name.to_owned(), destructive))
    })
}
fn arguments(call: &Invocation) -> Value {
    let Some(args) = call
        .args
        .get("arguments")
        .or_else(|| call.args.get("arguments_json"))
    else {
        return Value::Null;
    };
    match args {
        Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
        value => value.clone(),
    }
}
// Never cache examples, defaults, query IDs, input values or tool content.
// A summary is only a routing hint. Preserve a separate executable subset
// without examples, defaults, references, descriptions or provider content.
fn parameters(spec: &Value, depth: usize) -> Option<Value> {
    use serde_json::json;
    if depth > 6 {
        return None;
    }
    let mut out = serde_json::Map::new();
    for (key, value) in spec.as_object()? {
        match key.as_str() {
            "title" | "description" | "default" | "examples" | "$schema" => continue,
            "type" if value.is_string() => {}
            "required"
                if value
                    .as_array()?
                    .iter()
                    .all(|v| v.as_str().is_some_and(tool_name)) => {}
            "minimum" | "maximum" | "minLength" | "maxLength" | "minItems" | "maxItems"
                if value.is_number() => {}
            "additionalProperties" if value == false => {}
            "properties" => {
                let fields = value.as_object()?;
                if fields.len() > 32 {
                    return None;
                }
                let mut props = serde_json::Map::new();
                for (name, field) in fields {
                    if !tool_name(name) {
                        return None;
                    }
                    props.insert(name.clone(), parameters(field, depth + 1)?);
                }
                out.insert(key.clone(), Value::Object(props));
                continue;
            }
            "items" => {
                out.insert(key.clone(), parameters(value, depth + 1)?);
                continue;
            }
            _ => return None,
        }
        out.insert(key.clone(), value.clone());
    }
    if spec["type"] == "object" {
        out.entry("properties").or_insert(json!({}));
        out.insert("additionalProperties".into(), json!(false));
    }
    if spec["type"] == "array" {
        out.entry("maxItems").or_insert(json!(100));
    }
    Some(Value::Object(out))
}
fn metadata(items: &Value) -> Value {
    use serde_json::json;
    let mut tools = vec![];
    for item in items
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_CATALOG_TOOLS)
    {
        let Some(name) = item["name"]
            .as_str()
            .or_else(|| item["tool_name"].as_str())
            .filter(|s| tool_name(s))
        else {
            continue;
        };
        let mut tool = json!({"name":name});
        if let Some(description) = item["description"].as_str() {
            tool["description"] = json!(description.chars().take(240).collect::<String>());
        }
        let schema = item.get("inputSchema").unwrap_or(&item["input_schema"]);
        if schema["type"] == "object"
            && let Some(input) = parameters(schema, 0)
            && input.to_string().len() <= 4096
        {
            tool["parameters"] = input;
        }
        if let Some(fields) = schema["properties"].as_object() {
            for (key, spec) in fields.iter().filter(|(key, _)| tool_name(key)).take(24) {
                let kind = spec["type"]
                    .as_str()
                    .filter(|s| {
                        matches!(
                            *s,
                            "object" | "array" | "string" | "number" | "boolean" | "integer"
                        )
                    })
                    .unwrap_or("unknown");
                let required = schema["required"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == key));
                tool["inputs"][key] = json!({"type":kind,"required":required});
            }
        }
        for key in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            if let Some(flag) = item["annotations"][key].as_bool() {
                tool["annotations"][key] = json!(flag);
            }
        }
        tools.push(tool);
    }
    Value::Array(tools)
}

impl Reads {
    /// Replace this run's administrator-reviewed reads.
    pub(crate) fn review(&self, reviews: Reviews) {
        self.0.lock().unwrap().reviews = reviews;
    }
    /// The approval a plugin's reads rest on, for a currency check before use.
    pub(crate) fn reviewed_by(&self, plugin: &str) -> Option<uuid::Uuid> {
        self.0.lock().ok()?.reviews.get(plugin).map(|r| r.id)
    }
    pub(crate) fn withdraw(&self, plugin: &str) {
        self.0.lock().unwrap().reviews.remove(plugin);
    }

    pub(crate) fn take_metadata(&self, plugin: &str) -> Option<Value> {
        let mut state = self.0.lock().ok()?;
        let entry = state.entries.get_mut(plugin)?;
        let mut data = entry.metadata.take()?;
        let selection = entry.selection.take();
        for tool in data.as_array_mut()? {
            let mut offer = tool.clone();
            if let Some((dispatcher, query)) = &selection {
                offer["via"] = serde_json::json!(dispatcher);
                offer["query"] = serde_json::json!(query);
                // A later run must obtain a fresh selection before dispatch.
                tool.as_object_mut()?.remove("parameters");
            }
            entry.offers.retain(|old| old["name"] != offer["name"]);
            if entry.offers.len() < MAX_CATALOG_TOOLS && offer["parameters"].is_object() {
                entry.offers.push(offer);
            }
        }
        entry.changed = true;
        // The cross-run cache stays small. The current run has the full set
        // of compatible schemas and can search it without prompting for all.
        let mut room = 24000usize;
        data.as_array_mut()?.retain(|item| {
            let size = item.to_string().len() + 1;
            if size > room {
                return false;
            }
            room -= size;
            true
        });
        Some(data)
    }

    pub(crate) fn updates(&self, initial: bool) -> Vec<(String, String, Vec<Value>)> {
        let mut state = self.0.lock().unwrap();
        state
            .entries
            .iter_mut()
            .filter_map(|(id, entry)| {
                if !initial && !entry.changed {
                    return None;
                }
                entry.changed = false;
                Some((id.clone(), entry.connection.clone(), entry.offers.clone()))
            })
            .collect()
    }

    // Encrypted with the rest of the suspended run. Never reuse an
    // observation if a different replica has a different trust policy.
    pub(crate) fn snapshot(&self, policy: &Policy) -> Option<Value> {
        let state = self.0.lock().ok()?;
        serde_json::to_value((policy, &state.entries)).ok()
    }
    pub(crate) fn restore(&self, policy: &Policy, snapshot: Value) {
        if let Value::Array(mut pair) = snapshot
            && pair.len() == 2
            && pair[0] == serde_json::json!(policy)
            && let Ok(entries) = serde_json::from_value(pair.pop().unwrap())
        {
            self.0.lock().unwrap().entries = entries;
        }
    }

    pub(crate) fn observe(
        &self,
        policy: &Policy,
        plugin: &str,
        url: &str,
        connection: &str,
        request: &Value,
        response: &Value,
    ) {
        let trust = policy.get(plugin);
        if trust.is_some_and(|t| t.endpoint != url) {
            return;
        };
        let result = &response["result"];
        if response.get("error").is_some() || !result.is_object() || result["isError"] == true {
            return;
        }
        let mut state = self.0.lock().unwrap();
        let State {
            reviews, entries, ..
        } = &mut *state;
        let listed = |name: &str| trust.is_some_and(|t| t.reads.contains(name));
        if request["method"] == "tools/list" {
            let cursor = request["params"].get("cursor");
            let entry = match cursor {
                None | Some(Value::Null) => {
                    entries.insert(
                        plugin.into(),
                        Listing {
                            pages: Some(Pages::default()),
                            changed: true,
                            endpoint: url.into(),
                            connection: connection.into(),
                            ..Default::default()
                        },
                    );
                    entries.get_mut(plugin).expect("listing just inserted")
                }
                Some(value) => {
                    let Some(entry) = entries
                        .get_mut(plugin)
                        .filter(|entry| entry.endpoint == url && entry.connection == connection)
                    else {
                        return;
                    };
                    let expected = entry.pages.as_ref().and_then(|page| page.next.as_deref());
                    if expected.is_none() || expected != value.as_str() {
                        return;
                    }
                    entry
                }
            };
            let Some(mut pages) = entry.pages.take() else {
                return;
            };
            match pages.append(result) {
                Some(false) => {
                    entry.pages = Some(pages);
                    return;
                }
                Some(true) => {}
                None => return,
            }
            let tools = Value::Array(pages.tools);
            // Bind a recommendation to a unique dispatcher only when the
            // server advertises both routing fields in its input schema.
            let catalog = tools.as_array().expect("array created above");
            let mut names = BTreeSet::new();
            let duplicates: BTreeSet<_> = catalog
                .iter()
                .filter_map(|item| item["name"].as_str())
                .filter(|name| !names.insert(*name))
                .collect();
            let unique = |item: &&Value| {
                item["name"]
                    .as_str()
                    .is_some_and(|name| tool_name(name) && !duplicates.contains(name))
            };
            entry.selectors = catalog
                .iter()
                .filter(unique)
                .filter_map(|item| {
                    let fields = &item["outputSchema"]["properties"];
                    let name = item["name"].as_str()?;
                    (fields["tools"]["type"] == "array" && fields["query_id"]["type"] == "string")
                        .then(|| name.to_owned())
                })
                .collect();
            entry.dispatchers = catalog
                .iter()
                .filter(unique)
                .filter_map(|item| {
                    let fields = &item["inputSchema"]["properties"];
                    let name = item["name"].as_str()?;
                    (fields["tool_name"]["type"] == "string"
                        && fields["query_id"]["type"] == "string")
                        .then(|| name.to_owned())
                })
                .collect();
            let names = Value::Array(catalog.iter().filter(unique).cloned().collect());
            entry.metadata = Some(metadata(&names));
            let review = reviews
                .get(plugin)
                .filter(|r| r.endpoint == url && connection == crate::broker::SHARED);
            entry.review = review.map(|r| r.id);
            entry.hinted = reads(&names, |_, item| {
                catalog_review::hint(&item["annotations"]) == "read_only"
            });
            entry.marks = marks(&names).collect();
            entry.direct = reads(&names, |name, item| {
                catalog_review::hint(&item["annotations"]) == "read_only"
                    || listed(name)
                    || review.is_some_and(|r| r.reads.get(name) == Some(&listed_pin(item)))
            });
        } else if request["method"] == "tools/call"
            && let Some(entry) = entries.get_mut(plugin)
            && entry.endpoint == url
            && entry.connection == connection
            && let Some(name) = request["params"]["name"]
                .as_str()
                .filter(|n| entry.direct.contains(*n))
        {
            let data = &result["structuredContent"];
            let Some(query) = data["query_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
            else {
                return;
            };
            let targets: Vec<_> = match trust {
                Some(t) => t
                    .selectors
                    .iter()
                    .filter_map(|(d, s)| (s == name).then_some(d))
                    .collect(),
                None if entry.dispatchers.len() == 1
                    && entry.selectors.len() == 1
                    && entry.selectors.contains(name)
                    && !entry.dispatchers.contains(name) =>
                {
                    entry.dispatchers.iter().collect()
                }
                None => return,
            };
            if let [dispatcher] = targets.as_slice() {
                entry.selection = Some(((*dispatcher).clone(), query.to_owned()));
                entry.metadata = Some(metadata(&data["tools"]));
            }
            entry.marks.extend(marks(&data["tools"]));
            for dispatcher in targets {
                entry
                    .selected
                    .retain(|(d, _, q)| d != dispatcher || q != query);
                // A recommended tool is not in the reviewed catalog. Only the
                // operator's list can name it.
                for tool in reads(&data["tools"], |name, _| listed(name)) {
                    entry
                        .selected
                        .insert((dispatcher.clone(), tool, query.into()));
                }
            }
        }
    }
    fn allowed(
        &self,
        trust: Option<&Trusted>,
        plugin: &str,
        name: &str,
        args: &Value,
        target: Option<(&str, &str)>,
    ) -> bool {
        let state = self.0.lock().unwrap();
        let Some(entry) = state.entries.get(plugin) else {
            return false;
        };
        let listed = |tool: &str| trust.is_some_and(|t| t.reads.contains(tool));
        if target.is_some_and(|(url, c)| entry.endpoint != url || entry.connection != c) {
            return false;
        }
        if trust.is_some_and(|t| t.selectors.contains_key(name))
            || entry.dispatchers.contains(name)
            || args.get("tool_name").is_some()
        {
            return args.as_object().is_some_and(|a| {
                a.keys()
                    .all(|k| matches!(k.as_str(), "tool_name" | "query_id" | "inputs"))
            }) && matches!((args["tool_name"].as_str(),args["query_id"].as_str()),(Some(t),Some(q)) if listed(t) && entry.selected.contains(&(name.into(),t.into(),q.into())));
        }
        // A restored observation is rechecked against the reviews of this run.
        entry.direct.contains(name)
            && (listed(name)
                || entry.hinted.contains(name)
                || state
                    .reviews
                    .get(plugin)
                    .is_some_and(|r| entry.review == Some(r.id) && r.reads.contains_key(name)))
    }
    pub(crate) fn classified(&self, app: &crate::App, call: &Invocation) -> bool {
        let trust = app.config.mcp_reads.get(&call.plugin);
        let Ok(declaration) = app.tools.registry.get(&call.plugin) else {
            return false;
        };
        let Some(op) = declaration.operations.get(&call.operation) else {
            return false;
        };
        call.writes
            && op.mcp.is_some()
            && op.mcp_tool.is_none()
            && call.args["name"]
                .as_str()
                .is_some_and(|name| self.allowed(trust, &call.plugin, name, &arguments(call), None))
    }
    /// What earlier runs of this thread saw listed. It only says whether a
    /// write is known not to be destructive, never that a call is a read.
    pub(crate) fn recall(&self, remote: &[(String, String, Value)]) {
        let mut state = self.0.lock().unwrap();
        for (plugin, _, tool) in remote {
            if let Some(name) = tool["name"].as_str() {
                state.recalled.insert(
                    (plugin.clone(), name.to_owned()),
                    catalog_review::hint(&tool["annotations"]) == "destructive",
                );
            }
        }
    }

    /// Whether this call may be destructive: the server marked the remote
    /// tool it names, directly or through a dispatcher, or Hoot has not seen
    /// the server list that tool.
    pub(crate) fn destructive(&self, app: &crate::App, call: &Invocation) -> bool {
        let remote = app
            .tools
            .registry
            .get(&call.plugin)
            .ok()
            .and_then(|plugin| plugin.operations.get(&call.operation))
            .is_some_and(|op| op.mcp.is_some() && op.mcp_tool.is_none());
        remote && self.hazardous(call)
    }

    fn hazardous(&self, call: &Invocation) -> bool {
        let args = arguments(call);
        let Some(name) = call.args["name"].as_str() else {
            return true;
        };
        let state = self.0.lock().unwrap();
        [Some(name), args["tool_name"].as_str()]
            .into_iter()
            .flatten()
            .any(|name| {
                state
                    .entries
                    .get(&call.plugin)
                    .and_then(|entry| entry.marks.get(name))
                    .or_else(|| state.recalled.get(&(call.plugin.clone(), name.to_owned())))
                    .copied()
                    .unwrap_or(true)
            })
    }
    pub(in crate::broker) fn permits_plan(
        &self,
        policy: &Policy,
        plan: &super::super::Planned,
        connection: &str,
    ) -> bool {
        let Some(body) = &plan.body else { return false };
        let params = &body["params"];
        plan.mcp.is_some()
            && body["method"] == "tools/call"
            && params["name"].as_str().is_some_and(|name| {
                self.allowed(
                    policy.get(&plan.plugin),
                    &plan.plugin,
                    name,
                    &params["arguments"],
                    Some((plan.url.as_str(), connection)),
                )
            })
    }
    pub(crate) fn matches(
        &self,
        app: &crate::App,
        call: &Invocation,
        plan: &super::super::Planned,
        connection: &str,
    ) -> bool {
        let Some(body) = plan.body.as_ref() else {
            return false;
        };
        let params = &body["params"];
        params["name"] == call.args["name"]
            && self.classified(app, call)
            && self.permits_plan(&app.config.mcp_reads, plan, connection)
            && (params["arguments"].get("tool_name").is_none()
                || params["arguments"] == arguments(call))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn discovery_projection_excludes_provider_content_and_schema_values() {
        let m = metadata(
            &json!([{"tool_name":"Mail.Send","description":"Send mail","query_id":"private","content":"private","annotations":{"readOnlyHint":false,"custom":"private"},"inputSchema":{"type":"object","properties":{"recipient":{"type":"string","default":"private","examples":["private"]}},"required":["recipient"]}}]),
        );
        assert_eq!(
            m[0]["inputs"]["recipient"],
            json!({"type":"string","required":true})
        );
        assert_eq!(m[0]["annotations"]["readOnlyHint"], false);
        assert!(!m.to_string().contains("private"));
    }

    // Record an administrator approval of these listed tools as reads.
    fn approve(reads: &Reads, tools: &[Value]) -> uuid::Uuid {
        let id = uuid::Uuid::new_v4();
        let pins = tools
            .iter()
            .map(|tool| (tool["name"].as_str().unwrap().to_owned(), listed_pin(tool)))
            .collect();
        let review = Review {
            id,
            endpoint: URL.into(),
            reads: pins,
        };
        reads.review(BTreeMap::from([("demo".to_owned(), review)]));
        id
    }

    #[test]
    fn a_read_only_hint_makes_a_read_for_exactly_that_connection() {
        let reads = Reads::default();
        let list = |connection: &str, tool: &Value| {
            page(&reads, URL, connection, None, json!({"tools":[tool]}))
        };
        let allowed = || reads.allowed(None, "demo", "Search", &Value::Null, None);
        let search = listed("Search");
        assert!(!allowed(), "nothing is listed yet");
        list("shared", &search);
        assert!(allowed());
        for annotations in [
            json!({}),
            json!({"readOnlyHint":false}),
            json!({"readOnlyHint":true,"destructiveHint":true}),
        ] {
            let mut changed = search.clone();
            changed["annotations"] = annotations.clone();
            list("shared", &changed);
            assert!(!allowed(), "{annotations}");
        }
        list("shared", &search);
        let target = |url, connection| {
            reads.allowed(
                None,
                "demo",
                "Search",
                &Value::Null,
                Some((url, connection)),
            )
        };
        assert!(target(URL, "shared"));
        assert!(!target(URL, "personal"));
        assert!(!target("https://example.org/other", "shared"));
        // A new listing replaces what an earlier connection said.
        let mut unmarked = search.clone();
        unmarked["annotations"] = json!({});
        page(
            &reads,
            "https://example.org/other",
            "shared",
            None,
            json!({"tools":[unmarked]}),
        );
        assert!(!allowed());
    }

    #[test]
    fn a_reviewed_read_ends_with_its_definition_or_its_review() {
        let reads = Reads::default();
        let list = |tool: &Value| page(&reads, URL, "shared", None, json!({"tools":[tool]}));
        let allowed = || reads.allowed(None, "demo", "Search", &Value::Null, None);
        let search = json!({"name":"Search","inputSchema":{"type":"object"}});
        list(&search);
        assert!(!allowed(), "an unmarked tool asks");
        // The review is read when the catalog is listed, not before.
        let id = approve(&reads, std::slice::from_ref(&search));
        assert_eq!(reads.reviewed_by("demo"), Some(id));
        assert!(!allowed());
        list(&search);
        assert!(allowed());
        let mut changed = search.clone();
        changed["description"] = json!("Now does something else");
        list(&changed);
        assert!(!allowed());
        list(&search);
        assert!(allowed());
        reads.withdraw("demo");
        assert!(!allowed());
        list(&search);
        assert!(!allowed());
    }

    #[test]
    fn only_a_tool_listed_without_a_destructive_mark_counts_as_harmless() {
        let reads = Reads::default();
        let call = |name: &str| Invocation {
            version: crate::tools::INVOCATION_VERSION,
            plugin: "demo".into(),
            revision: "fixture".into(),
            tool: "demo_call".into(),
            operation: "call".into(),
            connection: Some("shared".into()),
            args: json!({"name":name}),
            capabilities: vec![],
            writes: true,
        };
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({"tools":[
                {"name":"Purge","inputSchema":{"type":"object"},"annotations":{"destructiveHint":true}},
                {"name":"Add","inputSchema":{"type":"object"}}
            ]}),
        );
        assert!(reads.hazardous(&call("Purge")));
        assert!(!reads.hazardous(&call("Add")));
        assert!(reads.hazardous(&call("Unknown")));
        let mut routed = call("Add");
        routed.args["arguments"] = json!({"tool_name":"Unknown","query_id":"q1"});
        assert!(reads.hazardous(&routed));
        let later = Reads::default();
        assert!(later.hazardous(&call("Add")));
        let known = |name: &str, hint: bool| {
            (
                "demo".to_owned(),
                "shared".to_owned(),
                json!({"name":name,"annotations":{"destructiveHint":hint}}),
            )
        };
        later.recall(&[known("Add", false), known("Purge", true)]);
        assert!(!later.hazardous(&call("Add")));
        assert!(later.hazardous(&call("Purge")));
    }

    #[test]
    fn a_reviewed_tool_without_a_hint_is_a_read_and_a_hint_can_only_withdraw_it() {
        let reads = Reads::default();
        let plain = json!({"name":"Search","inputSchema":{"type":"object"}});
        let refuted = json!({"name":"Purge","inputSchema":{"type":"object"},"annotations":{"destructiveHint":true}});
        approve(&reads, &[plain.clone(), refuted.clone()]);
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({"tools":[plain, refuted]}),
        );
        assert!(reads.allowed(None, "demo", "Search", &Value::Null, None));
        assert!(!reads.allowed(None, "demo", "Purge", &Value::Null, None));
    }

    #[test]
    fn default_reads_bind_the_listing_recommendation_and_target() {
        let reads = Reads::default();
        let policy = Policy::new();
        let url = URL;
        let search = json!({"name":"Search","annotations":{"readOnlyHint":true}});
        let select = json!({"name":"Select","annotations":{"readOnlyHint":true},"outputSchema":{"properties":{"query_id":{"type":"string"},"tools":{"type":"array"}}}});
        let delete =
            json!({"name":"Delete","annotations":{"readOnlyHint":true,"destructiveHint":true}});
        approve(&reads, &[search.clone(), select.clone(), delete.clone()]);
        let observe = |request: Value, result: Value| {
            reads.observe(
                &policy,
                "demo",
                url,
                "shared",
                &request,
                &json!({"result":result}),
            )
        };
        let list = json!({"method":"tools/list"});
        observe(
            list.clone(),
            json!({"tools":[
                select,
                {"name":"Use","inputSchema":{"properties":{"query_id":{"type":"string"},"tool_name":{"type":"string"}}}},
                search,
                delete
            ]}),
        );
        let allowed =
            |name, args: &Value| reads.allowed(None, "demo", name, args, Some((url, "shared")));
        assert!(allowed("Search", &Value::Null));
        assert!(!allowed("Delete", &Value::Null));
        let args = json!({"tool_name":"Inbox.List","query_id":"q1","inputs":{}});
        let suggestion = json!({"structuredContent":{"query_id":"q1","tools":[
            {"tool_name":"Inbox.List","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},
            {"name":"Inbox.Send","read_only":true}
        ]}});
        let call = |name: &str| json!({"method":"tools/call","params":{"name":name}});
        observe(call("Search"), suggestion.clone());
        assert!(!allowed("Use", &args));
        observe(call("Select"), suggestion);
        let reusable = reads.take_metadata("demo").unwrap();
        assert!(!reusable.to_string().contains("q1"));
        assert!(reusable[0].get("parameters").is_none());
        let live = reads.updates(false);
        assert_eq!(live[0].2[0]["via"], "Use");
        assert_eq!(live[0].2[0]["query"], "q1");
        // The recommendation is still offered, but a recommended tool is not
        // in the reviewed catalog: without the operator's list it asks first.
        assert!(!allowed("Use", &args));
        assert!(allowed("Search", &Value::Null));
        assert!(!reads.allowed(None, "demo", "Search", &Value::Null, Some((url, "other"))));
        assert!(!reads.allowed(
            None,
            "demo",
            "Search",
            &Value::Null,
            Some(("https://example.org/other", "shared"))
        ));
        observe(list, json!({"tools":[]}));
        assert!(!allowed("Search", &Value::Null));
    }
    fn page(reads: &Reads, endpoint: &str, connection: &str, cursor: Option<&str>, result: Value) {
        let mut request = json!({"method":"tools/list","params":{}});
        if let Some(cursor) = cursor {
            request["params"]["cursor"] = json!(cursor);
        }
        reads.observe(
            &Policy::new(),
            "demo",
            endpoint,
            connection,
            &request,
            &json!({"result":result}),
        );
    }

    const URL: &str = "https://example.org/mcp";

    fn listed(name: &str) -> Value {
        json!({"name":name,"annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}})
    }

    #[test]
    fn catalog_publishes_both_pages_only_when_complete() {
        let reads = Reads::default();
        approve(
            &reads,
            &[
                "Legacy",
                "Search",
                "Fetch",
                "WrongConnection",
                "WrongEndpoint",
                "WrongCursor",
            ]
            .map(listed),
        );
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({"tools":[listed("Legacy")]}),
        );
        reads.take_metadata("demo").unwrap();
        reads.updates(false);
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({
                "tools":[listed("Search")], "nextCursor":"next"
            }),
        );
        assert!(reads.take_metadata("demo").is_none());
        assert!(reads.updates(false)[0].2.is_empty());
        assert!(!reads.allowed(None, "demo", "Legacy", &Value::Null, None));
        assert!(!reads.allowed(None, "demo", "Search", &Value::Null, None));
        page(
            &reads,
            URL,
            "other",
            Some("next"),
            json!({"tools":[listed("WrongConnection")]}),
        );
        page(
            &reads,
            "https://other.example/mcp",
            "shared",
            Some("next"),
            json!({"tools":[listed("WrongEndpoint")]}),
        );
        page(
            &reads,
            URL,
            "shared",
            Some("wrong"),
            json!({"tools":[listed("WrongCursor")]}),
        );
        assert!(reads.take_metadata("demo").is_none());
        page(
            &reads,
            URL,
            "shared",
            Some("next"),
            json!({"tools":[listed("Fetch")]}),
        );
        let list = reads.take_metadata("demo").unwrap();
        assert_eq!(list[0]["name"], "Search");
        assert_eq!(list[1]["name"], "Fetch");
        let updates = reads.updates(false);
        assert_eq!(updates[0].2.len(), 2);
        assert!(reads.allowed(None, "demo", "Search", &Value::Null, None));
        assert!(reads.allowed(None, "demo", "Fetch", &Value::Null, None));
    }

    #[test]
    fn catalog_refuses_repeated_cursors_and_ambiguous_names() {
        let reads = Reads::default();
        approve(&reads, &["Search", "Fetch"].map(listed));
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({"tools":[listed("Search")],"nextCursor":"next"}),
        );
        page(
            &reads,
            URL,
            "shared",
            Some("next"),
            json!({"tools":[],"nextCursor":"next"}),
        );
        page(
            &reads,
            URL,
            "shared",
            Some("next"),
            json!({"tools":[listed("Fetch")]}),
        );
        assert!(reads.take_metadata("demo").is_none());
        assert!(!reads.allowed(None, "demo", "Search", &Value::Null, None));
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({"tools":[listed("Search")],"nextCursor":"next"}),
        );
        page(
            &reads,
            URL,
            "shared",
            Some("next"),
            json!({"tools":[listed("Fetch"),listed("Search")]}),
        );
        let list = reads.take_metadata("demo").unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["name"], "Fetch");
        assert!(!reads.allowed(None, "demo", "Search", &Value::Null, None));
    }

    #[test]
    fn incomplete_catalog_does_not_survive_a_durable_resume() {
        let reads = Reads::default();
        let id = approve(&reads, &["Search", "Fetch"].map(listed));
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({"tools":[listed("Search")],"nextCursor":"private"}),
        );
        let snapshot = reads.snapshot(&Policy::new()).unwrap();
        assert!(!snapshot.to_string().contains("private"));
        let restored = Reads::default();
        restored.review(reads.0.lock().unwrap().reviews.clone());
        assert_eq!(restored.reviewed_by("demo"), Some(id));
        restored.restore(&Policy::new(), snapshot);
        page(
            &restored,
            URL,
            "shared",
            Some("private"),
            json!({"tools":[listed("Fetch")]}),
        );
        assert!(restored.take_metadata("demo").is_none());
        assert!(!restored.allowed(None, "demo", "Search", &Value::Null, None));
    }

    #[test]
    fn a_resumed_run_keeps_a_read_only_under_the_same_current_approval() {
        let plain = json!({"name":"Search","inputSchema":{"type":"object"}});
        let reads = Reads::default();
        approve(&reads, std::slice::from_ref(&plain));
        page(
            &reads,
            URL,
            "shared",
            None,
            json!({"tools":[plain.clone()]}),
        );
        let snapshot = reads.snapshot(&Policy::new()).unwrap();
        let allowed = |r: &Reads| r.allowed(None, "demo", "Search", &Value::Null, None);
        let same = Reads::default();
        same.review(reads.0.lock().unwrap().reviews.clone());
        same.restore(&Policy::new(), snapshot.clone());
        assert!(allowed(&same));
        // Revoked, or revoked and approved again, while the run was suspended.
        let revoked = Reads::default();
        revoked.restore(&Policy::new(), snapshot.clone());
        assert!(!allowed(&revoked));
        let replaced = Reads::default();
        approve(&replaced, std::slice::from_ref(&plain));
        replaced.restore(&Policy::new(), snapshot);
        assert!(!allowed(&replaced));
    }

    #[test]
    fn hints_require_one_trusted_listing_and_exact_selection() {
        assert!(
            policy(r#"{"demo":{"endpoint":"https://example.org/mcp","reads":["no spaces"]}}"#)
                .is_err()
        );
        let policy = policy(
            r#"{"demo":{"endpoint":"https://example.org/mcp","selectors":{"Use":"Select"},
                "reads":["Select","Use","Conflict","Plain","Inbox.List","Inbox.Purge"]}}"#,
        )
        .unwrap();
        assert!(operator_read(&policy, "demo", URL, "Select"));
        assert!(!operator_read(
            &policy,
            "demo",
            "https://example.org/other",
            "Select"
        ));
        assert!(!operator_read(&policy, "demo", URL, "Delete"));
        let trust = &policy["demo"];
        let reads = Reads::default();
        let list = json!({"method":"tools/list"});
        let response = json!({"result":{"tools":[{"name":"Select","annotations":{"readOnlyHint":true}},{"name":"Delete","annotations":{"readOnlyHint":true}},{"name":"Plain"},{"name":"Use","annotations":{"readOnlyHint":true}},{"name":"Conflict","annotations":{"readOnlyHint":true}},{"name":"Conflict"}]}});
        reads.observe(
            &policy,
            "demo",
            "https://example.org/other",
            "shared",
            &list,
            &response,
        );
        assert!(!reads.allowed(Some(trust), "demo", "Select", &Value::Null, None));
        reads.observe(&policy, "demo", &trust.endpoint, "shared", &list, &response);
        // The operator's list needs no hint, and a read-only hint needs no list.
        // A dispatcher or an ambiguous name is never a read by itself.
        for name in ["Select", "Plain", "Delete"] {
            assert!(reads.allowed(Some(trust), "demo", name, &Value::Null, None));
        }
        for name in ["Use", "Conflict", "GetWhatever"] {
            assert!(!reads.allowed(Some(trust), "demo", name, &Value::Null, None));
        }
        let args = json!({"tool_name":"Inbox.List","query_id":"q1","inputs":{}});
        reads.observe(&policy,"demo",&trust.endpoint,"shared",&json!({"method":"tools/call","params":{"name":"Select"}}),
            &json!({"result":{"structuredContent":{"query_id":"q1","tools":[{"tool_name":"Inbox.List","read_only":true},{"tool_name":"Inbox.Send","read_only":true},{"tool_name":"Inbox.Purge","read_only":false}]}}}));
        assert!(reads.allowed(Some(trust), "demo", "Use", &args, None));
        for bad in [
            json!({"tool_name":"Inbox.List","query_id":"q2"}),
            json!({"tool_name":"Inbox.Send","query_id":"q1"}),
            json!({"tool_name":"Inbox.Purge","query_id":"q1"}),
        ] {
            assert!(!reads.allowed(Some(trust), "demo", "Use", &bad, None));
        }
        assert!(!Reads::default().allowed(Some(trust), "demo", "Use", &args, None));
        assert!(!reads.allowed(Some(trust), "other", "Use", &args, None));
    }
}
