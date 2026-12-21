//! Read-only paginated catalog preview. A preview is not an approved grant.
use super::skill_review::{ApprovedTransport, MAX_RESPONSE, Request, complete};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const PAGES: u32 = 16;
const TOOLS: usize = 512;
const BYTES: usize = 2 * MAX_RESPONSE;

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

impl Reviewed<'_> {
    /// An explicitly reviewed read's name, for policy validation.
    pub(crate) fn read_name(&self) -> Option<&str> {
        (self.access == "read").then_some(self.tool.name.as_str())
    }

    /// A selected tool not marked read-only, for policy validation.
    pub(crate) fn write_name(&self) -> Option<&str> {
        (self.access == "write").then_some(self.tool.name.as_str())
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
            ensure!(bytes <= BYTES, "MCP catalog exceeds byte budget");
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
