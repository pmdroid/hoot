//! Reviewed catalog reads use native Rig schemas and the existing read budget.
//! They do not call the planner or affect approval/resume paths.
use super::*;
use crate::{
    App, Job,
    broker::mcp::{
        catalog_channel::{self, LiveRun},
        catalog_runtime::{self, ChannelAccess},
    },
};

pub(super) struct Reviewed {
    pub(super) shape: schema::Shape,
    pub(super) document: remote::rank::Document,
    pub(super) scope: catalog_runtime::Scope,
    pub(super) name: String,
}

impl Offer {
    pub(in crate::agent) fn catalog_used(&self) -> bool {
        !self.catalog_used.lock().unwrap().is_empty()
    }

    pub(super) async fn check_catalog_results(&self, dispatch: &Dispatch) -> Result<(), Failure> {
        let used = self
            .catalog_used
            .lock()
            .map_err(|_| Failure::Revoked)?
            .clone();
        if used.is_empty() {
            return Ok(());
        }
        let Dispatch::Host(ctx) = dispatch else {
            return Err(Failure::Revoked);
        };
        let access = LiveRun(ctx.scope.clone());
        for scope in used {
            if access
                .current(&scope)
                .await
                .map_err(|_| Failure::Revoked)?
                .as_ref()
                != Some(&scope)
            {
                return Err(Failure::Revoked);
            }
        }
        Ok(())
    }

    pub(in crate::agent) async fn register_catalog_reads(
        self: &Arc<Self>,
        builder: rig::AgentBuilder,
        run: Arc<(App, Job)>,
    ) -> rig::AgentBuilder {
        let definitions = self.catalog_definitions(run).await;
        if definitions.is_empty() {
            return builder;
        }
        let mut tools = rig::tool::ToolSet::default();
        for definition in definitions {
            tools.add_dynamic_tool(definition);
        }
        builder.retrieved_tools(remote::ACTIVE_LIMIT, remote::Index(self.clone()), tools)
    }

    pub(crate) async fn catalog_definitions(
        self: &Arc<Self>,
        run: Arc<(App, Job)>,
    ) -> Vec<DynamicTool> {
        let access = Arc::new(LiveRun(run.clone()));
        let Ok(Ok(tables)) =
            tokio::time::timeout(std::time::Duration::from_secs(5), access.offers()).await
        else {
            return vec![];
        };
        let mut definitions = vec![];
        for (scope, tool) in tables {
            let Ok(shape) = schema::Shape::compile(&tool.input_schema) else {
                continue;
            };
            let digest = format!(
                "{:x}",
                Sha256::digest(format!("{}/{}", scope.plugin, tool.name))
            );
            let display = format!("{}_{}", scope.plugin, tool.name)
                .replace(['.', '-'], "_")
                .to_ascii_lowercase();
            let name = format!(
                "mcp_catalog_{}_{}",
                &display[..display.len().min(40)],
                &digest[..10]
            );
            if self.get(&name).is_some() || extra::host_owned(&name) || memory::owned(&name) {
                continue;
            }
            let Ok(key) = ToolName::new(name.clone()) else {
                continue;
            };
            let Ok(mut checked) = self.catalog_reads.lock() else {
                continue;
            };
            if checked.contains_key(&name) {
                continue;
            }
            let document =
                remote::rank::Document::new(&scope.plugin, &tool.name, &tool.description);
            checked.insert(
                name,
                Reviewed {
                    shape,
                    document,
                    scope: scope.clone(),
                    name: tool.name.clone(),
                },
            );
            drop(checked);
            let description = format!("Run the approved read {} / {}.", scope.plugin, tool.name);
            let access = access.clone();
            let app = run.0.clone();
            let offer = self.clone();
            definitions.push(DynamicTool::new(
                key,
                description,
                tool.input_schema,
                move |args| {
                    let (scope, name, access, app, offer) = (
                        scope.clone(),
                        tool.name.clone(),
                        access.clone(),
                        app.clone(),
                        offer.clone(),
                    );
                    Box::pin(async move {
                        let result = catalog_runtime::invoke(
                            &app,
                            &access.0.1,
                            access.clone(),
                            &scope,
                            &name,
                            args,
                        )
                        .await;
                        if let Some(data) = result.ok().and_then(project) {
                            catalog_channel::record_read(&app, &access.0.1, &scope)
                                .await
                                .map_err(|_| ToolExecutionError::from_error(Failure::Revoked))?;

                            let mut reads = offer
                                .catalog_used
                                .lock()
                                .map_err(|_| ToolExecutionError::from_error(Failure::Revoked))?;
                            if !reads.contains(&scope) {
                                reads.push(scope);
                            }
                            return Ok(ToolOutput::text(data));
                        }
                        Ok(ToolOutput::text(
                            "Catalog read unavailable. No write was attempted.",
                        ))
                    })
                },
            ));
        }
        definitions
    }
}

// Ignore all non-text MCP content (including resources, links and images).
// Until generic output-schema projection ships, only bounded plain text is
// returned, explicitly labeled as untrusted content rather than evidence.
fn project(data: Value) -> Option<String> {
    let items = data["content"].as_array()?;
    if items.len() > 8 {
        return None;
    }
    let text: Vec<_> = items
        .iter()
        .filter(|item| item["type"] == "text")
        .filter_map(|item| item["text"].as_str())
        .collect();
    let text = text.join("\n");
    if text.is_empty() || text.len() > 8192 {
        return None;
    }
    Some(json!({"untrusted_mcp_text":text}).to_string())
}

#[cfg(test)]
#[test]
fn catalog_output_is_only_bounded_untrusted_text() {
    let result = project(json!({"content":[{"type":"resource","resource":{"uri":"https://secret.test"}},
        {"type":"text","text":"<b>Plain provider data</b>"}], "structuredContent":{"secret":"omit"}})).unwrap();
    assert!(result.contains("untrusted_mcp_text") && result.contains("Plain provider data"));
    assert!(!result.contains("secret"));
    assert!(project(json!({"content":[{"type":"text","text":"x".repeat(8193)}]})).is_none());
}

#[cfg(test)]
#[tokio::test]
async fn catalog_reads_use_shared_bm25_retrieval_budget() {
    use rig::vector_store::{VectorStoreIndex, request::VectorSearchRequest};

    let offer = Arc::new(Offer::default());
    let scope = catalog_runtime::Scope {
        workspace: "synthetic".into(),
        generation: 1,
        channel: "C1".into(),
        opt_in: uuid::Uuid::new_v4(),
        plugin: "ops".into(),
        connection: "shared".into(),
        approval: uuid::Uuid::new_v4(),
        fingerprint: "fixture".into(),
        endpoint: "https://mcp.example.test".into(),
    };
    for i in 0..512 {
        let name = if i == 511 {
            "read_monitor_quartz".to_owned()
        } else {
            format!("read_monitor_{i}")
        };
        let tool = Reviewed {
            shape: schema::Shape::compile(
                &json!({"type":"object","properties":{},"additionalProperties":false}),
            )
            .unwrap(),
            document: remote::rank::Document::new("ops", &name, ""),
            scope: scope.clone(),
            name: name.clone(),
        };
        offer.catalog_reads.lock().unwrap().insert(name, tool);
    }
    let index = remote::Index(offer);
    let sites = index
        .top_n_ids(
            VectorSearchRequest::builder()
                .query("monitor quartz")
                .samples(32)
                .build(),
        )
        .await
        .unwrap();
    assert_eq!(sites.len(), remote::ACTIVE_LIMIT);
    assert_eq!(sites[0].id, "read_monitor_quartz");
    assert!(
        sites
            .iter()
            .all(|tool| tool.id.starts_with("read_monitor_"))
    );
}
