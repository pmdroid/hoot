//! Trust only broker-observed hints from the same gateway and connection in this run.
use super::tool_name;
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
                .all(|(d, s)| tool_name(d) && tool_name(s) && d != s),
            "invalid MCP read policy"
        );
    }
    Ok(entries)
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Listing {
    #[serde(skip)]
    metadata: Option<Value>,
    endpoint: String,
    connection: String,
    direct: BTreeSet<String>,
    dispatchers: BTreeSet<String>,
    selectors: BTreeSet<String>,
    selected: BTreeSet<(String, String, String)>,
}
#[derive(Default, Clone)]
pub(crate) struct Reads(Arc<Mutex<BTreeMap<String, Listing>>>);

fn hints(tools: &Value, allow_legacy: bool) -> BTreeSet<String> {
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
        let a = &item["annotations"];
        if !seen.insert(name) {
            safe.remove(name);
            continue;
        }
        if (a["readOnlyHint"] == true || (allow_legacy && item["read_only"] == true))
            && a.get("readOnlyHint").is_none_or(|v| v == true)
            && item.get("read_only").is_none_or(|v| v == true)
            && a.get("destructiveHint").is_none_or(|v| v == false)
            && item.get("tool_name").is_none_or(|v| v == name)
        {
            safe.insert(name.to_owned());
        }
    }
    safe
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
// Keep a bounded flat schema summary for planning, not for validation.
fn metadata(items: &Value) -> Value {
    use serde_json::json;
    let mut tools = vec![];
    let mut room = 24000usize;
    for item in items.as_array().into_iter().flatten().take(128) {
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
        let size = tool.to_string().len() + 1;
        if size <= room {
            room -= size;
            tools.push(tool);
        }
    }
    Value::Array(tools)
}

impl Reads {
    pub(crate) fn take_metadata(&self, plugin: &str) -> Option<Value> {
        self.0.lock().ok()?.get_mut(plugin)?.metadata.take()
    }

    // Encrypted with the rest of the suspended run. Never reuse an
    // observation if a different replica has a different trust policy.
    pub(crate) fn snapshot(&self, policy: &Policy) -> Option<Value> {
        let entries = self.0.lock().ok()?;
        serde_json::to_value((policy, &*entries)).ok()
    }
    pub(crate) fn restore(&self, policy: &Policy, snapshot: Value) {
        if let Value::Array(mut pair) = snapshot
            && pair.len() == 2
            && pair[0] == serde_json::json!(policy)
            && let Ok(entries) = serde_json::from_value(pair.pop().unwrap())
        {
            *self.0.lock().unwrap() = entries;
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
        let mut entries = self.0.lock().unwrap();
        if request["method"] == "tools/list" {
            // Bind a recommendation to a unique dispatcher only when the
            // server advertises both routing fields in its input schema.
            let selectors = result["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let fields = &item["outputSchema"]["properties"];
                    let name = item["name"].as_str()?;
                    (fields["tools"]["type"] == "array" && fields["query_id"]["type"] == "string")
                        .then(|| name.to_owned())
                })
                .collect();
            let dispatchers = result["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let fields = &item["inputSchema"]["properties"];
                    let name = item["name"].as_str()?;
                    (tool_name(name)
                        && fields["tool_name"]["type"] == "string"
                        && fields["query_id"]["type"] == "string")
                        .then(|| name.to_owned())
                })
                .collect();
            entries.insert(
                plugin.into(),
                Listing {
                    metadata: Some(metadata(&result["tools"])),
                    endpoint: url.into(),
                    connection: connection.into(),
                    dispatchers,
                    selectors,
                    direct: hints(&result["tools"], false),
                    ..Default::default()
                },
            );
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
            if !targets.is_empty() {
                entry.metadata = Some(metadata(&data["tools"]));
            }
            for dispatcher in targets {
                entry
                    .selected
                    .retain(|(d, _, q)| d != dispatcher || q != query);
                for tool in hints(&data["tools"], trust.is_some()) {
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
        let entries = self.0.lock().unwrap();
        let Some(entry) = entries.get(plugin) else {
            return false;
        };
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
            }) && matches!((args["tool_name"].as_str(),args["query_id"].as_str()),(Some(t),Some(q)) if entry.selected.contains(&(name.into(),t.into(),q.into())));
        }
        entry.direct.contains(name)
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

    #[test]
    fn default_reads_bind_the_listing_recommendation_and_target() {
        let reads = Reads::default();
        let policy = Policy::new();
        let url = "https://example.org/mcp";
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
                {"name":"Select","annotations":{"readOnlyHint":true},"outputSchema":{"properties":{"query_id":{"type":"string"},"tools":{"type":"array"}}}},
                {"name":"Use","inputSchema":{"properties":{"query_id":{"type":"string"},"tool_name":{"type":"string"}}}},
                {"name":"Search","annotations":{"readOnlyHint":true}},
                {"name":"Delete","annotations":{"readOnlyHint":true,"destructiveHint":true}}
            ]}),
        );
        let allowed =
            |name, args: &Value| reads.allowed(None, "demo", name, args, Some((url, "shared")));
        assert!(allowed("Search", &Value::Null));
        assert!(!allowed("Delete", &Value::Null));
        let args = json!({"tool_name":"Inbox.List","query_id":"q1","inputs":{}});
        let suggestion = json!({"structuredContent":{"query_id":"q1","tools":[
            {"tool_name":"Inbox.List","annotations":{"readOnlyHint":true}},
            {"name":"Inbox.Send","read_only":true}
        ]}});
        let call = |name: &str| json!({"method":"tools/call","params":{"name":name}});
        observe(call("Search"), suggestion.clone());
        assert!(!allowed("Use", &args));
        observe(call("Select"), suggestion);
        assert!(allowed("Use", &args));
        assert!(!allowed(
            "Use",
            &json!({"tool_name":"Inbox.Send","query_id":"q1"})
        ));
        assert!(!allowed(
            "Use",
            &json!({"tool_name":"Inbox.List","query_id":"q2"})
        ));
        assert!(!reads.allowed(None, "demo", "Use", &args, Some((url, "other"))));
        assert!(!reads.allowed(
            None,
            "demo",
            "Use",
            &args,
            Some(("https://example.org/other", "shared"))
        ));
        observe(list, json!({"tools":[]}));
        assert!(!allowed("Use", &args));
    }
    #[test]
    fn hints_require_one_trusted_listing_and_exact_selection() {
        let policy = policy(
            r#"{"demo":{"endpoint":"https://example.org/mcp","selectors":{"Use":"Select"}}}"#,
        )
        .unwrap();
        let trust = &policy["demo"];
        let reads = Reads::default();
        let list = json!({"method":"tools/list"});
        let response = json!({"result":{"tools":[{"name":"Select","annotations":{"readOnlyHint":true}},{"name":"Delete","read_only":true},{"name":"Use","annotations":{"readOnlyHint":true}},{"name":"Conflict","annotations":{"readOnlyHint":true}},{"name":"Conflict"}]}});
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
        assert!(reads.allowed(Some(trust), "demo", "Select", &Value::Null, None));
        for name in ["Use", "Delete", "Conflict", "GetWhatever"] {
            assert!(!reads.allowed(Some(trust), "demo", name, &Value::Null, None));
        }
        let args = json!({"tool_name":"Inbox.List","query_id":"q1","inputs":{}});
        reads.observe(&policy,"demo",&trust.endpoint,"shared",&json!({"method":"tools/call","params":{"name":"Select"}}),
            &json!({"result":{"structuredContent":{"query_id":"q1","tools":[{"tool_name":"Inbox.List","read_only":true},{"tool_name":"Inbox.Send"}]}}}));
        assert!(reads.allowed(Some(trust), "demo", "Use", &args, None));
        for bad in [
            json!({"tool_name":"Inbox.List","query_id":"q2"}),
            json!({"tool_name":"Inbox.Send","query_id":"q1"}),
        ] {
            assert!(!reads.allowed(Some(trust), "demo", "Use", &bad, None));
        }
        assert!(!Reads::default().allowed(Some(trust), "demo", "Use", &args, None));
        assert!(!reads.allowed(Some(trust), "other", "Use", &args, None));
    }
}
