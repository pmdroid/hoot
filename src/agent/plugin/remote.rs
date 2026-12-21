//! Rig sees a native tool. Only the original, granted dispatcher can run it.
//! An offer is local to one run, including approval pauses.
use super::*;
use broker::mcp::reads::Reads;
use rig::{
    tool::{ToolSet, server::ToolServerHandle},
    vector_store::{
        VectorSearchIdResult, VectorSearchResult, VectorStoreError, VectorStoreIndex,
        request::{Filter, VectorSearchRequest},
    },
};

pub(super) const SEARCH: &str = "hoot_find_mcp_tools";
const DISCOVERY_ROUNDS: usize = 6;
pub(super) const ACTIVE_LIMIT: usize = 8;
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
        let terms = words(&self.query);
        (!terms.is_empty() && terms.len() <= 12).then_some(terms)
    }
}

fn words(value: &str) -> Vec<String> {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

pub(super) fn search_effect(raw: &str) -> Option<Effect> {
    serde_json::from_str::<Query>(raw).ok()?.terms()?;
    Some(Effect::BoundedLocal(DISCOVERY_ROUNDS))
}

pub(super) struct Route {
    plugin: String,
    dispatcher: String,
    name: String,
    description: String,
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
    pub(super) fn remote_active(&self, name: &str) -> bool {
        name != SEARCH || !self.remote.lock().unwrap().is_empty()
    }

    fn ranked(&self, terms: &[String], limit: usize) -> Vec<(String, Arc<Route>, usize)> {
        let routes = self.remote.lock().unwrap();
        let mut matches = Vec::new();
        for (alias, route) in routes.iter() {
            let names = words(&format!("{} {}", route.plugin, route.name));
            let info = words(&route.description);
            let score: usize = terms
                .iter()
                .map(|term| {
                    if names.contains(term) {
                        4
                    } else if names.iter().any(|name| name.starts_with(term)) {
                        2
                    } else if info.contains(term) {
                        1
                    } else {
                        0
                    }
                })
                .sum();
            if score > 0 {
                matches.push((alias.clone(), route.clone(), score));
            }
        }
        matches.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        matches.truncate(limit);
        matches
    }

    pub(super) fn remote_search(self: &Arc<Self>, dispatch: Dispatch) -> Option<DynamicTool> {
        if self.skills.dispatchers.is_empty() {
            return None;
        }
        let offer = self.clone();
        Some(DynamicTool::new(
            ToolName::new(SEARCH).expect("stable tool name"),
            "Find relevant tools in authorized MCP catalogs. Search by app, operation, or capability. Matching tools become available on the next turn.",
            json!({"type":"object","properties":{"query":{"type":"string","minLength":1,"maxLength":160}},"required":["query"],"additionalProperties":false}),
            move |args| {
                let offer = offer.clone();
                let dispatch = dispatch.clone();
                Box::pin(async move {
                    offer.search_remote(&dispatch, args).await.map_err(ToolExecutionError::from_error)
                })
            },
        ).with_annotations(ToolAnnotations { read_only_hint: Some(true), ..Default::default() }))
    }

    async fn search_remote(&self, dispatch: &Dispatch, args: Value) -> Result<ToolOutput, Failure> {
        let query: Query = serde_json::from_value(args).map_err(|_| Failure::Model)?;
        let terms = query.terms().ok_or(Failure::Model)?;
        let matches = self.ranked(&terms, ACTIVE_LIMIT);
        let dispatchers: Vec<_> = matches
            .iter()
            .map(|(_, route, _)| route.dispatcher.as_str())
            .collect();
        self.authorize(dispatch, &dispatchers).await?;
        let routes = self.remote.lock().unwrap();
        let mut selected = self.remote_selected.lock().unwrap();
        selected.clear();
        let found: Vec<_> = matches
            .into_iter()
            .filter_map(|(alias, route, _)| {
                if !routes
                    .get(&alias)
                    .is_some_and(|current| Arc::ptr_eq(current, &route))
                {
                    return None;
                }
                selected.insert(alias.clone());
                Some(json!({"tool":alias,"plugin":route.plugin,"name":route.name}))
            })
            .collect();
        Ok(ToolOutput::text(
            json!({"matches":found,"limit":ACTIVE_LIMIT}).to_string(),
        ))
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
        let mut selected: Vec<_> = self
            .0
            .remote_selected
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect();
        selected.sort_unstable();
        selected.truncate(limit);
        let mut result: Vec<_> = selected
            .into_iter()
            .map(|id| VectorSearchIdResult {
                id,
                score: f64::MAX,
            })
            .collect();
        let words = words(&req.query().chars().take(4096).collect::<String>());
        for (id, _, score) in self.0.ranked(&words, limit) {
            if result.len() >= limit {
                break;
            }
            if !result.iter().any(|item| item.id == id) {
                result.push(VectorSearchIdResult {
                    id,
                    score: score as f64,
                });
            }
        }
        Ok(result)
    }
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
            self.offer
                .remote_selected
                .lock()
                .unwrap()
                .retain(|alias| routes.contains_key(alias));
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
        if self.offer.get(&alias).is_some() || extra::host_owned(&alias) || memory::owned(&alias) {
            return None;
        }
        let key = ToolName::new(alias.clone()).ok()?;
        let route = Arc::new(Route {
            plugin: plugin.into(),
            dispatcher: t.name.clone(),
            name: name.into(),
            description: item["description"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(240)
                .collect(),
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
