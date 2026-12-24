//! Read-only paginated catalog preview. A preview is not an approved grant.
use super::skill_review::{ApprovedTransport, MAX_RESPONSE, Request, complete};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const PAGES: u32 = 16;
const TOOLS: usize = 512;
pub(super) const MAX_CATALOG_BYTES: usize = 4 * MAX_RESPONSE;

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tool {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    untrusted_annotations: Option<Value>,
}

/// What the server claims about a tool. It decides whether the tool counts as
/// a read or a write unless an admin chose otherwise.
pub(crate) fn hint(annotations: &Value) -> &'static str {
    if annotations
        .get("destructiveHint")
        .is_some_and(|v| v != false)
    {
        return "destructive";
    }
    match annotations.get("readOnlyHint") {
        Some(Value::Bool(true)) => "read_only",
        Some(_) => "not_read_only",
        None => "none",
    }
}

pub(crate) fn refuted(annotations: &Value) -> bool {
    matches!(hint(annotations), "destructive" | "not_read_only")
}

const HINTS: [&str; 4] = [
    "readOnlyHint",
    "destructiveHint",
    "idempotentHint",
    "openWorldHint",
];

/// Digest of what a review showed for one tool. It covers only the fields
/// that both the review client and the run's MCP client preserve.
pub(crate) fn pin(
    description: &str,
    input: &Value,
    output: Option<&Value>,
    annotations: &Value,
) -> String {
    let hints: serde_json::Map<_, _> = HINTS
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), annotations.get(key)?.clone())))
        .collect();
    let mut reviewed = json!({"description": description, "input": input,
        "output": output.filter(|v| !v.is_null()), "hints": hints});
    reviewed.sort_all_objects();
    format!("{:x}", Sha256::digest(reviewed.to_string()))
}

/// One row of the read list shown at review: the server's unverified hint
/// and whether calls to the tool run as reads or ask for confirmation first.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct ReadStatus<'a> {
    name: &'a str,
    hint: &'static str,
    read: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'static str>,
}

impl Tool {
    fn annotations(&self) -> &Value {
        self.untrusted_annotations.as_ref().unwrap_or(&Value::Null)
    }
    pub(crate) fn hint(&self) -> &'static str {
        hint(self.annotations())
    }
    /// Digest of this exact definition.
    pub(crate) fn pin(&self) -> String {
        pin(
            &self.description,
            &self.input_schema,
            self.output_schema.as_ref(),
            self.annotations(),
        )
    }
    /// `marked` is the administrator's read mark, `operator` the operator
    /// policy's. Either makes a read unless the server's hint refutes it, and
    /// a tool the server calls read-only needs neither.
    pub(crate) fn read_status(&self, marked: bool, operator: bool) -> ReadStatus<'_> {
        let hint = hint(self.annotations());
        let read = hint == "read_only" || ((marked || operator) && !refuted(self.annotations()));
        let source = read.then_some(if hint == "read_only" {
            "server"
        } else if marked {
            "approval"
        } else {
            "operator"
        });
        ReadStatus {
            name: &self.name,
            hint,
            read,
            source,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Selection {
    All,
    Subset { names: Vec<String> },
}

#[derive(Serialize)]
pub(crate) struct Reviewed<'a> {
    tool: &'a Tool,
    access: &'static str,
}

impl<'a> Reviewed<'a> {
    pub(crate) fn tool(&self) -> &'a Tool {
        self.tool
    }
    pub(crate) fn read(&self) -> bool {
        self.access == "read"
    }
    /// Marked as a read although the server reports it can change data.
    pub(crate) fn refuted_read(&self) -> bool {
        self.read() && refuted(self.tool.annotations())
    }
}

pub(crate) fn select<'a>(
    catalog: &'a [Tool],
    selection: Selection,
    read_only: Vec<String>,
) -> Result<(Vec<Reviewed<'a>>, usize)> {
    fn unique(names: Vec<String>) -> Result<BTreeSet<String>> {
        ensure!(names.len() <= TOOLS, "too many selected tools");
        let size = names.len();
        let set: BTreeSet<_> = names.into_iter().collect();
        ensure!(
            set.len() == size && set.iter().all(|n| super::tool_name(n)),
            "invalid or duplicate tool name"
        );
        Ok(set)
    }
    let selected = match selection {
        Selection::All => catalog.iter().map(|t| t.name.clone()).collect(),
        Selection::Subset { names } => unique(names)?,
    };
    ensure!(!selected.is_empty(), "choose at least one tool");
    let read_only = unique(read_only)?;
    ensure!(
        read_only.is_subset(&selected),
        "read-only tool must be selected"
    );
    let reviewed: Vec<_> = catalog
        .iter()
        .filter(|t| selected.contains(&t.name))
        .map(|t| Reviewed {
            tool: t,
            access: if read_only.contains(&t.name) {
                "read"
            } else {
                "write"
            },
        })
        .collect();
    ensure!(reviewed.len() == selected.len(), "unknown tool name");
    Ok((reviewed, read_only.len()))
}

pub(crate) async fn list(mut transport: impl ApprovedTransport) -> Result<Vec<Tool>> {
    let result = complete(&mut transport, Request::Discover, 1).await?;
    ensure!(
        result["capabilities"]["tools"].is_object()
            && result
                .get("acceptedVersion")
                .is_none_or(|v| v == super::SDK_VERSION)
            && result["supportedVersions"]
                .as_array()
                .is_some_and(|v| { v.iter().any(|item| item == super::SDK_VERSION) }),
        "server has not negotiated MCP tools"
    );
    list_pages(&mut StatelessPages(&mut transport)).await
}

/// A page source is negotiated and credential-bound before entering the
/// shared budget, schema and pagination checks.
#[async_trait::async_trait]
pub(super) trait PageSource: Send {
    async fn next(&mut self, cursor: Option<&str>, id: u32) -> Result<Value>;
}

struct StatelessPages<'a, T>(&'a mut T);

#[async_trait::async_trait]
impl<T: ApprovedTransport> PageSource for StatelessPages<'_, T> {
    async fn next(&mut self, cursor: Option<&str>, id: u32) -> Result<Value> {
        complete(self.0, Request::ToolList(cursor), id).await
    }
}

pub(super) async fn list_pages(pages: &mut impl PageSource) -> Result<Vec<Tool>> {
    let mut tools = BTreeMap::new();
    let mut cursors = BTreeSet::new();
    let mut cursor = None;
    let mut bytes = 0;
    for id in 2..=PAGES + 1 {
        let result = pages.next(cursor.as_deref(), id).await?;
        let page = result["tools"]
            .as_array()
            .context("invalid MCP tool list")?;
        ensure!(
            tools.len() + page.len() <= TOOLS,
            "MCP catalog exceeds item budget"
        );
        for item in page {
            let name = item["name"]
                .as_str()
                .filter(|name| super::tool_name(name))
                .context("invalid MCP tool name")?;
            let schema = &item["inputSchema"];
            ensure!(schema.is_object(), "invalid MCP tool input schema");
            bytes += serde_json::to_vec(item)?.len();
            ensure!(
                bytes <= MAX_CATALOG_BYTES,
                "MCP catalog exceeds byte budget"
            );
            let description = item
                .get("description")
                .map(|value| value.as_str().context("invalid MCP tool description"))
                .transpose()?
                .unwrap_or_default();
            ensure!(
                tools
                    .insert(
                        name.to_owned(),
                        Tool {
                            name: name.into(),
                            description: description.into(),
                            input_schema: schema.clone(),
                            output_schema: item.get("outputSchema").cloned(),
                            untrusted_annotations: item.get("annotations").cloned(),
                        }
                    )
                    .is_none(),
                "duplicate MCP tool"
            );
        }
        let Some(next) = result.get("nextCursor") else {
            return Ok(tools.into_values().collect());
        };
        let next = next
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 512 && !v.chars().any(char::is_control))
            .context("invalid MCP catalog cursor")?;
        ensure!(
            cursors.insert(next.to_owned()),
            "repeated MCP catalog cursor"
        );
        cursor = Some(next.to_owned());
    }
    bail!("MCP catalog exceeds page budget")
}

pub(crate) fn fingerprint(items: &[Tool], reviewed_scope: &Value) -> Result<String> {
    let mut review = json!({"scope": reviewed_scope, "tools": items});
    review.sort_all_objects();
    let body = serde_json::to_vec(&review)?;
    Ok(format!("{:x}", Sha256::digest(body)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::collections::VecDeque;

    struct Mock(VecDeque<(Option<&'static str>, Value)>);

    #[async_trait]
    impl ApprovedTransport for Mock {
        async fn send(&mut self, request: Request<'_>, id: u32) -> Result<Vec<u8>> {
            let (cursor, mut result) = self.0.pop_front().context("unexpected call")?;
            assert_eq!(
                request,
                if id == 1 {
                    Request::Discover
                } else {
                    Request::ToolList(cursor)
                }
            );
            result["resultType"] = json!("complete");
            result["ttlMs"] = json!(1000);
            result["cacheScope"] = json!("private");
            Ok(serde_json::to_vec(
                &json!({"jsonrpc":"2.0","id":id,"result":result}),
            )?)
        }
    }

    fn mock(pages: Vec<(Option<&'static str>, Value)>) -> Mock {
        let discovery = (
            None,
            json!({"capabilities":{"tools":{}},
            "supportedVersions":[super::super::SDK_VERSION]}),
        );
        Mock(std::iter::once(discovery).chain(pages).collect())
    }

    fn tool(name: String) -> Value {
        json!({"name":name, "inputSchema":{"type":"object","properties":{"x":{"type":"string"}}}})
    }

    #[tokio::test]
    async fn previews_all_pages_and_pins_exact_schema_and_scope() {
        let first: Vec<_> = (1..=40).map(|i| tool(format!("tool{i}"))).collect();
        let mut second = tool("second".into());
        let preview = |second: Value| {
            mock(vec![
                (None, json!({"tools":first,"nextCursor":"page-two"})),
                (Some("page-two"), json!({"tools":[second]})),
            ])
        };
        let original = list(preview(second.clone())).await.unwrap();
        assert_eq!(original.len(), 41);
        let scope = json!({"revision":1});
        let digest = fingerprint(&original, &scope).unwrap();
        second["inputSchema"]["properties"]["x"]["type"] = json!("integer");
        let changed = list(preview(second)).await.unwrap();
        assert_ne!(digest, fingerprint(&changed, &scope).unwrap());
        assert_ne!(
            digest,
            fingerprint(&original, &json!({"revision":2})).unwrap()
        );
    }

    #[tokio::test]
    async fn duplicate_and_repeated_cursor_fail_without_partial_preview() {
        let item = tool("same".into());
        for later in [
            json!({"tools":[item]}),
            json!({"tools":[],"nextCursor":"again"}),
        ] {
            let result = list(mock(vec![
                (None, json!({"tools":[item],"nextCursor":"again"})),
                (Some("again"), later),
            ]))
            .await;
            assert!(result.is_err());
        }
    }
    #[tokio::test]
    async fn oversized_catalog_and_missing_tool_capability_are_rejected() {
        let tools: Vec<_> = (0..=TOOLS).map(|i| tool(format!("tool{i}"))).collect();
        assert!(
            list(mock(vec![(None, json!({"tools": tools}))]))
                .await
                .is_err()
        );
        assert!(
            list(Mock(VecDeque::from([(
                None,
                json!({"capabilities":{"resources":{}},
                "supportedVersions":[super::super::SDK_VERSION]}),
            )])))
            .await
            .is_err()
        );
    }
    #[tokio::test]
    async fn read_list_shows_the_hint_and_what_a_call_will_do() {
        let mut items = vec![tool("plain".into())];
        for (name, annotations) in [
            ("hinted", json!({"readOnlyHint":true})),
            ("writes", json!({"readOnlyHint":false})),
            (
                "purges",
                json!({"readOnlyHint":true,"destructiveHint":true}),
            ),
        ] {
            let mut item = tool(name.into());
            item["annotations"] = annotations;
            items.push(item);
        }
        let catalog = list(mock(vec![(None, json!({"tools":items}))]))
            .await
            .unwrap();
        let status = |name: &str, marked, operator| {
            let tool = catalog.iter().find(|t| t.name == name).unwrap();
            serde_json::to_value(tool.read_status(marked, operator)).unwrap()
        };
        // A read-only hint is enough. A mark makes a read unless the hint refutes it.
        assert_eq!(
            status("hinted", false, false),
            json!({"name":"hinted","hint":"read_only","read":true,"source":"server"})
        );
        assert_eq!(
            status("hinted", true, false),
            json!({"name":"hinted","hint":"read_only","read":true,"source":"server"})
        );
        assert_eq!(
            status("plain", false, true),
            json!({"name":"plain","hint":"none","read":true,"source":"operator"})
        );
        assert_eq!(
            status("writes", true, true),
            json!({"name":"writes","hint":"not_read_only","read":false})
        );
        assert_eq!(status("purges", true, false)["hint"], "destructive");
        let (marked, _) = select(
            &catalog,
            Selection::All,
            vec!["plain".into(), "writes".into()],
        )
        .unwrap();
        let refuted: Vec<_> = marked.iter().filter(|r| r.refuted_read()).collect();
        assert_eq!(refuted.len(), 1);
        assert_eq!(refuted[0].tool().name, "writes");
    }

    #[tokio::test]
    async fn pin_matches_the_run_clients_listing_and_changes_with_the_tool() {
        let mut raw = tool("search".into());
        raw["description"] = json!("Search documents");
        raw["outputSchema"] = json!({"type":"object"});
        raw["annotations"] = json!({"readOnlyHint":true,"vendor":"dropped by the run client"});
        raw["title"] = json!("Search");
        let reviewed = list(mock(vec![(None, json!({"tools":[raw.clone()]}))]))
            .await
            .unwrap();
        let listed = |raw: &Value| {
            let typed: rmcp::model::Tool = serde_json::from_value(raw.clone()).unwrap();
            let item = serde_json::to_value(typed).unwrap();
            pin(
                item["description"].as_str().unwrap_or_default(),
                &item["inputSchema"],
                item.get("outputSchema"),
                &item["annotations"],
            )
        };
        assert_eq!(reviewed[0].pin(), listed(&raw));
        for (key, value) in [
            ("description", json!("Search and delete documents")),
            ("inputSchema", json!({"type":"object"})),
            ("outputSchema", json!({"type":"object","properties":{}})),
            (
                "annotations",
                json!({"readOnlyHint":true,"openWorldHint":true}),
            ),
        ] {
            let mut changed = raw.clone();
            changed[key] = value;
            assert_ne!(reviewed[0].pin(), listed(&changed), "{key}");
        }
    }

    #[tokio::test]
    async fn approval_selects_exact_tools_and_requires_explicit_reads() {
        let mut first = tool("alpha".into());
        first["annotations"] = json!({"readOnlyHint":true});
        let catalog = list(mock(vec![(
            None,
            json!({"tools":[first, tool("beta".into())]}),
        )]))
        .await
        .unwrap();
        let (items, reads) = select(&catalog, Selection::All, vec!["beta".into()]).unwrap();
        assert_eq!(reads, 1);
        assert_eq!((items[0].access, items[1].access), ("write", "read"));
        let (subset, _) = select(
            &catalog,
            Selection::Subset {
                names: vec!["alpha".into()],
            },
            vec![],
        )
        .unwrap();
        assert_eq!(subset.len(), 1);
        assert!(
            select(
                &catalog,
                Selection::Subset {
                    names: vec!["alpha".into()]
                },
                vec!["beta".into()]
            )
            .is_err()
        );
        assert!(
            select(
                &catalog,
                Selection::Subset {
                    names: vec!["unknown".into()]
                },
                vec![]
            )
            .is_err()
        );
        assert!(
            select(
                &catalog,
                Selection::Subset {
                    names: vec!["alpha".into(), "alpha".into()]
                },
                vec![]
            )
            .is_err()
        );
    }
}
