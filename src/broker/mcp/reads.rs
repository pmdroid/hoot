//! Trust only raw replies from an operator-pinned endpoint in this run.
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
    direct: BTreeSet<String>,
    selected: BTreeSet<(String, String, String)>,
}
#[derive(Default, Clone)]
pub(crate) struct Reads(Arc<Mutex<BTreeMap<String, Listing>>>);

fn hints(tools: &Value, listing: bool) -> BTreeSet<String> {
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
        if (a["readOnlyHint"] == true || (!listing && item["read_only"] == true))
            && a["readOnlyHint"] != false
            && item["read_only"] != false
            && a["destructiveHint"] != true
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
        request: &Value,
        response: &Value,
    ) {
        let Some(trust) = policy.get(plugin).filter(|t| t.endpoint == url) else {
            return;
        };
        let result = &response["result"];
        if response.get("error").is_some() || !result.is_object() || result["isError"] == true {
            return;
        }
        let mut entries = self.0.lock().unwrap();
        if request["method"] == "tools/list" {
            entries.insert(
                plugin.into(),
                Listing {
                    direct: hints(&result["tools"], true),
                    ..Default::default()
                },
            );
        } else if request["method"] == "tools/call"
            && let Some(entry) = entries.get_mut(plugin)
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
            for (dispatcher, selector) in &trust.selectors {
                if selector != name {
                    continue;
                }
                entry
                    .selected
                    .retain(|(d, _, q)| d != dispatcher || q != query);
                for tool in hints(&data["tools"], false) {
                    entry
                        .selected
                        .insert((dispatcher.clone(), tool, query.into()));
                }
            }
        }
    }
    fn allowed(&self, trust: &Trusted, plugin: &str, name: &str, args: &Value) -> bool {
        let entries = self.0.lock().unwrap();
        let Some(entry) = entries.get(plugin) else {
            return false;
        };
        if trust.selectors.contains_key(name) {
            return args.as_object().is_some_and(|a| {
                a.keys()
                    .all(|k| matches!(k.as_str(), "tool_name" | "query_id" | "inputs"))
            }) && matches!((args["tool_name"].as_str(),args["query_id"].as_str()),(Some(t),Some(q)) if entry.selected.contains(&(name.into(),t.into(),q.into())));
        }
        entry.direct.contains(name)
    }
    pub(crate) fn classified(&self, app: &crate::App, call: &Invocation) -> bool {
        let Some(trust) = app.config.mcp_reads.get(&call.plugin) else {
            return false;
        };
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
                .is_some_and(|name| self.allowed(trust, &call.plugin, name, &arguments(call)))
    }
    pub(crate) fn matches(
        &self,
        app: &crate::App,
        call: &Invocation,
        plan: &super::super::Planned,
    ) -> bool {
        let Some(trust) = app.config.mcp_reads.get(&call.plugin) else {
            return false;
        };
        let Some(body) = plan.body.as_ref() else {
            return false;
        };
        let params = &body["params"];
        plan.mcp.is_some()
            && plan.url.as_str() == trust.endpoint
            && body["method"] == "tools/call"
            && params["name"] == call.args["name"]
            && self.classified(app, call)
            && params["name"].as_str().is_some_and(|name| {
                !trust.selectors.contains_key(name) || params["arguments"] == arguments(call)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
            &list,
            &response,
        );
        assert!(!reads.allowed(trust, "demo", "Select", &Value::Null));
        reads.observe(&policy, "demo", &trust.endpoint, &list, &response);
        assert!(reads.allowed(trust, "demo", "Select", &Value::Null));
        for name in ["Use", "Delete", "Conflict", "GetWhatever"] {
            assert!(!reads.allowed(trust, "demo", name, &Value::Null));
        }
        let args = json!({"tool_name":"Inbox.List","query_id":"q1","inputs":{}});
        reads.observe(&policy,"demo",&trust.endpoint,&json!({"method":"tools/call","params":{"name":"Select"}}),
            &json!({"result":{"structuredContent":{"query_id":"q1","tools":[{"tool_name":"Inbox.List","read_only":true},{"tool_name":"Inbox.Send"}]}}}));
        assert!(reads.allowed(trust, "demo", "Use", &args));
        for bad in [
            json!({"tool_name":"Inbox.List","query_id":"q2"}),
            json!({"tool_name":"Inbox.Send","query_id":"q1"}),
        ] {
            assert!(!reads.allowed(trust, "demo", "Use", &bad));
        }
        assert!(!Reads::default().allowed(trust, "demo", "Use", &args));
        assert!(!reads.allowed(trust, "other", "Use", &args));
    }
}
