//! Trust only broker-observed hints from the same gateway and connection in this run.
use super::tool_name;
use crate::tools::Invocation;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

#[derive(serde::Deserialize)]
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
#[derive(Default)]
struct Listing {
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
impl Reads {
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
