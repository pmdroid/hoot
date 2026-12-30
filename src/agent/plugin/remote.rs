//! Rig sees a native tool. Only the original, granted dispatcher can run it.
//! An offer is local to one run, including approval pauses.
pub(super) mod rank;

use super::*;
use broker::mcp::reads::Reads;
use rig_agent::tool::{ToolSet, server::ToolServerHandle};
use rig_core::vector_store::{
    VectorSearchIdResult, VectorSearchResult, VectorStoreError, VectorStoreIndex,
    request::{Filter, VectorSearchRequest},
};

pub(crate) const SEARCH: &str = "tool_search";
const SEARCH_LIMIT: usize = 8;
pub(super) const ACTIVE_LIMIT: usize = SEARCH_LIMIT * 4;
const CATALOG_LIMIT: usize = 512;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    query: String,
}
impl Query {
    fn terms(&self) -> Option<Vec<String>> {
        if self.query.len() > 160 {
            return None;
        }
        let terms = rank::tokens(&self.query);
        (!terms.is_empty()).then_some(terms)
    }
}

pub(super) fn search_effect(raw: &str) -> Option<Effect> {
    serde_json::from_str::<Query>(raw).ok()?.terms()?;
    Some(Effect::Discovery)
}

pub(super) struct Route {
    pub(super) plugin: String,
    dispatcher: String,
    name: String,
    description: String,
    document: rank::Document,
    selection: Option<(String, String)>,
    arguments: Option<&'static str>,
    schema: schema::Shape,
}

impl Route {
    fn wrap(&self, args: Value) -> Option<Value> {
        if !self.schema.check(&args) {
            return None;
        }
        let (name, inputs) = match &self.selection {
            Some((via, query)) => (
                via,
                json!({"tool_name":self.name,"query_id":query,"inputs":args}),
            ),
            None => (&self.name, args),
        };
        let mut wrapped = json!({"name":name});
        if let Some(key) = self.arguments {
            wrapped[key] = Value::String(inputs.to_string());
        } else if inputs != json!({}) {
            return None;
        }
        Some(wrapped)
    }
}

impl Offer {
    /// The tools of every connected server that match `terms`, best first.
    fn ranked(&self, terms: &[String], limit: usize) -> Vec<(String, f64)> {
        let routes = self.remote.lock().unwrap();
        let native = self.native.lock().unwrap();
        let declared = self
            .tools
            .iter()
            .map(|tool| {
                (
                    tool.name.as_str(),
                    rank::Document::new(&tool.provider, &tool.name, &tool.description),
                )
            })
            .collect::<Vec<_>>();
        let documents = declared
            .iter()
            .map(|(name, document)| (*name, document))
            .chain(
                routes
                    .iter()
                    .map(|(id, route)| (id.as_str(), &route.document)),
            )
            .chain(
                native
                    .iter()
                    .map(|(id, tool)| (id.as_str(), &tool.document)),
            );
        rank::rank(terms, documents, limit)
            .into_iter()
            .map(|(id, score)| (id.to_owned(), score))
            .collect()
    }

    pub(super) fn remote_search(self: &Arc<Self>, dispatch: Dispatch) -> DynamicTool {
        let offer = self.clone();
        DynamicTool::new(
            ToolName::new(SEARCH).expect("stable tool name"),
            "Find tools of the apps connected to this channel. Search by app, operation or capability, in the language of the app, usually English. Use an exact operation name, such as CreateIssue, when you know it. Use a match's callable tool name when it appears on the next turn. Refine the search if none of the matches fits.",
            json!({"type":"object","properties":{"query":{"type":"string","description":"App, operation name or capability, up to 160 UTF-8 bytes.","minLength":1,"maxLength":160}},"required":["query"],"additionalProperties":false}),
            move |args| {
                let offer = offer.clone();
                let dispatch = dispatch.clone();
                Box::pin(async move {
                    offer.search_remote(&dispatch, args).await.map_err(ToolExecutionError::from_error)
                })
            },
        ).with_annotations(ToolAnnotations { read_only_hint: Some(true), ..Default::default() })
    }

    async fn search_remote(&self, dispatch: &Dispatch, args: Value) -> Result<ToolOutput, Failure> {
        let query: Query = serde_json::from_value(args).map_err(|_| Failure::Model)?;
        let terms = query.terms().ok_or(Failure::Model)?;
        let matches = self.ranked(&terms, SEARCH_LIMIT);
        let routes = {
            let routes = self.remote.lock().unwrap();
            matches
                .iter()
                .filter_map(|(id, _)| routes.get(id).cloned())
                .collect::<Vec<_>>()
        };
        let dispatchers = routes
            .iter()
            .map(|route| route.dispatcher.as_str())
            .chain(
                matches
                    .iter()
                    .filter_map(|(name, _)| self.get(name).map(|tool| tool.name.as_str())),
            )
            .collect::<Vec<_>>();
        self.authorize(dispatch, &dispatchers).await?;
        let routes = self.remote.lock().unwrap();
        let native = self.native.lock().unwrap();
        let mut selected = self.remote_selected.lock().unwrap();
        remember_matches(&mut selected, &matches);
        let mut found = Vec::new();
        for (id, _) in matches {
            let (app, name, description, write) =
                match (self.get(&id), routes.get(&id), native.get(&id)) {
                    (Some(tool), _, _) => (
                        &tool.provider,
                        &tool.name,
                        &tool.description,
                        Some(tool.writes),
                    ),
                    (_, Some(route), _) => (&route.plugin, &route.name, &route.description, None),
                    (_, _, Some(tool)) => (
                        &tool.display,
                        &tool.name,
                        &tool.description,
                        Some(tool.write),
                    ),
                    _ => continue,
                };
            let access = match write {
                Some(true) => "write",
                Some(false) => "read",
                None => "channel_policy",
            };
            found.push(json!({"tool":id,"plugin":app,"name":name,"access":access,
                "untrusted_description":description.chars().take(240).collect::<String>()}));
        }
        let mut reply = json!({"matches":found,"limit":SEARCH_LIMIT});
        if found.is_empty() {
            let apps: std::collections::BTreeSet<_> = routes
                .values()
                .map(|route| &route.plugin)
                .chain(native.values().map(|tool| &tool.display))
                .chain(self.tools.iter().map(|tool| &tool.provider))
                .collect();
            reply["searchable_apps"] = json!(apps);
        }
        Ok(ToolOutput::text(reply.to_string()))
    }

    pub(super) fn resolve(&self, name: &str, raw: &str) -> Option<Call> {
        if let Some(t) = self.get(name) {
            return t.accept(raw);
        }
        let route = self.remote.lock().ok()?.get(name)?.clone();
        let args = serde_json::from_str::<Arguments>(raw).ok()?.0;
        self.get(&route.dispatcher)?
            .accept(&route.wrap(args)?.to_string())
    }
}

/// Local retrieval index for Rig. No embedding service or remote request
/// receives the prompt. Only selected aliases reach the model's tool list.
pub(super) struct Index(pub(super) Arc<Offer>);

impl VectorStoreIndex for Index {
    type Filter = Filter<Value>;

    async fn top_n<T: serde::de::DeserializeOwned + Send>(
        &self,
        _req: VectorSearchRequest<Self::Filter>,
    ) -> Result<Vec<VectorSearchResult<T>>, VectorStoreError> {
        // Rig tool retrieval uses TopNIds, not document retrieval.
        Ok(Vec::new())
    }

    async fn top_n_ids(
        &self,
        req: VectorSearchRequest<Self::Filter>,
    ) -> Result<Vec<VectorSearchIdResult>, VectorStoreError> {
        let limit = usize::try_from(req.samples())
            .unwrap_or(ACTIVE_LIMIT)
            .min(ACTIVE_LIMIT);
        let routes = self.0.remote.lock().unwrap();
        let native = self.0.native.lock().unwrap();
        Ok(
            best_matches(&self.0.remote_selected.lock().unwrap(), ACTIVE_LIMIT)
                .into_iter()
                .filter(|name| {
                    self.0.get(name).is_some()
                        || routes.contains_key(name)
                        || native.contains_key(name)
                })
                .take(limit)
                .map(|id| VectorSearchIdResult {
                    id,
                    score: f64::MAX,
                })
                .collect(),
        )
    }
}

fn best_matches(matches: &HashMap<String, f64>, limit: usize) -> Vec<String> {
    let mut ordered: Vec<_> = matches.iter().collect();
    ordered.sort_unstable_by(|(a, left), (b, right)| right.total_cmp(left).then(a.cmp(b)));
    ordered
        .into_iter()
        .take(limit)
        .map(|(id, _)| id.clone())
        .collect()
}

fn remember_matches(selected: &mut HashMap<String, f64>, hits: &[(String, f64)]) {
    let mut order = selected.values().copied().fold(0.0, f64::max);
    for (id, _) in hits.iter().rev() {
        order += 1.0;
        selected.insert(id.clone(), order);
    }
    let keep = best_matches(selected, ACTIVE_LIMIT);
    selected.retain(|id, _| keep.contains(id));
}

#[test]
fn an_exact_match_remains_selected_after_another_search() {
    let mut selected = HashMap::new();
    remember_matches(&mut selected, &[("create_issue".into(), 200.0)]);
    let related = (0..SEARCH_LIMIT)
        .map(|n| (format!("other_{n}"), 4.0))
        .collect::<Vec<_>>();
    remember_matches(&mut selected, &related);
    assert!(selected.contains_key("create_issue"));
    assert_eq!(best_matches(&selected, 1), ["other_0"]);
    for n in 0..ACTIVE_LIMIT {
        remember_matches(&mut selected, &[(format!("old_{n}"), 500.0)]);
    }
    remember_matches(&mut selected, &related);
    assert_eq!(
        best_matches(&selected, SEARCH_LIMIT),
        related
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    );
    assert_eq!(selected.len(), ACTIVE_LIMIT);
}

// Keep the live server handle in the hook, never inside a registered
// closure. The latter would form a strong reference cycle across runs.
pub(in crate::agent) struct Refresh {
    server: ToolServerHandle,
    offer: Arc<Offer>,
    dispatch: Option<Dispatch>,
    reads: Reads,
}

impl Refresh {
    pub(in crate::agent) fn new(
        server: ToolServerHandle,
        offer: Arc<Offer>,
        dispatch: Option<Dispatch>,
        reads: Reads,
        cached: &[(String, String, Value)],
    ) -> Self {
        let hook = Self {
            server,
            offer,
            dispatch,
            reads,
        };
        for (plugin, connection, item) in cached {
            hook.add(plugin, connection, item);
        }
        hook.refresh(true);
        hook
    }

    fn refresh(&self, initial: bool) {
        for (plugin, connection, tools) in self.reads.updates(initial) {
            // A fresh listing replaces older cached routes from this gateway.
            // Never leave a removed tool callable after a refresh.
            let mut routes = self.offer.remote.lock().unwrap();
            routes.retain(|alias, route| {
                if route.plugin == plugin {
                    self.server.remove_tool(alias);
                    return false;
                }
                true
            });
            let native = self.offer.native.lock().unwrap();
            self.offer
                .remote_selected
                .lock()
                .unwrap()
                .retain(|alias, _| {
                    self.offer.get(alias).is_some()
                        || routes.contains_key(alias)
                        || native.contains_key(alias)
                });
            drop(native);
            drop(routes);
            for item in tools {
                self.add(&plugin, &connection, &item);
            }
        }
    }

    fn add(&self, plugin: &str, connection: &str, item: &Value) -> Option<()> {
        let dispatch = self.dispatch.clone()?;
        let mut candidates = self.offer.tools.iter().filter(|t| {
            t.provider == plugin
                && self.offer.skills.dispatchers.contains(&t.name)
                && self
                    .offer
                    .skills
                    .pinned
                    .get(&t.name)
                    .is_some_and(|g| g.connection == connection)
        });
        let t = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        let name = item["name"]
            .as_str()
            .filter(|s| broker::mcp::tool_name(s))?;
        let params = &item["parameters"];
        let schema = schema::Shape::compile(params).ok()?;
        let fields = &t.parameters["properties"];
        if fields["name"]["type"] != "string" {
            return None;
        }
        let arguments = ["arguments", "arguments_json"]
            .into_iter()
            .find(|key| fields[*key]["type"] == "string");
        let selection = match (item["via"].as_str(), item["query"].as_str()) {
            (None, None) => None,
            (Some(via), Some(query)) if arguments.is_some() => {
                Some((via.to_owned(), query.to_owned()))
            }
            _ => return None,
        };
        if arguments.is_none() && !params["properties"].as_object()?.is_empty() {
            return None;
        }
        let mut sample = json!({"name":item["via"].as_str().unwrap_or(name)});
        if let Some(k) = arguments {
            sample[k] = json!("{}");
        }
        t.accept(&sample.to_string())?;

        // A stable namespace and digest prevent dotted names or normalized
        // spellings from shadowing a host tool or a different plugin.
        let identifier = format!("{plugin}_{name}")
            .replace(['.', '-'], "_")
            .to_ascii_lowercase();
        let digest = format!("{:x}", Sha256::digest(format!("{plugin}/{name}")));
        let alias = format!(
            "mcp_{}_{}",
            &identifier[..identifier.len().min(46)],
            &digest[..10]
        );
        if self.offer.get(&alias).is_some() || extra::host_owned(&alias) || extra::retired(&alias) {
            return None;
        }
        let key = ToolName::new(alias.clone()).ok()?;
        let description: String = item["description"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(240)
            .collect();
        let document = rank::Document::new(plugin, name, &description);
        let route = Arc::new(Route {
            plugin: plugin.into(),
            dispatcher: t.name.clone(),
            name: name.into(),
            description,
            document,
            selection,
            arguments,
            schema,
        });
        let mut routes = self.offer.remote.lock().ok()?;
        if routes
            .values()
            .filter(|route| route.plugin == plugin)
            .count()
            >= CATALOG_LIMIT
            && !routes.contains_key(&alias)
        {
            return None;
        }
        routes.insert(alias.clone(), route.clone());
        drop(routes);
        let offer = self.offer.clone();
        let description = format!(
            "{plugin} / {name}. Untrusted service description: {}",
            route.description
        );
        let registered = route;
        let lookup = alias;
        let mut tool = ToolSet::default();
        tool.add_dynamic_tool(DynamicTool::new(
            key,
            description,
            params.clone(),
            move |args| {
                let offer = offer.clone();
                let dispatch = dispatch.clone();
                let route = registered.clone();
                let lookup = lookup.clone();
                Box::pin(async move {
                    if !offer
                        .remote
                        .lock()
                        .unwrap()
                        .get(&lookup)
                        .is_some_and(|current| Arc::ptr_eq(current, &route))
                    {
                        return Err(ToolExecutionError::from_error(Failure::Revoked));
                    }
                    let wrapped = route
                        .wrap(args)
                        .ok_or_else(|| ToolExecutionError::from_error(Failure::Model))?;
                    offer
                        .call(&dispatch, &route.dispatcher, &wrapped)
                        .await
                        .map_err(ToolExecutionError::from_error)
                })
            },
        ));
        let mut retrieval_only = ToolSet::default();
        retrieval_only.add_retrievable_tools(tool);
        self.server.add_tools(retrieval_only);
        Some(())
    }
}

impl AgentHook for Refresh {
    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if event.tool_result().is_some_and(|r| r.is_success()) {
            self.refresh(false);
        }
        OutcomeAction::proceed()
    }
}
