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

pub(super) const SEARCH: &str = "hoot_find_mcp_tools";
pub(super) const ACTIVE_LIMIT: usize = 8;
// Tools that ran earlier in the thread or run keep at most this many slots.
const CONTINUITY: usize = 4;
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
        (!terms.is_empty() && terms.len() <= 12).then_some(terms)
    }
}

pub(super) fn search_effect(raw: &str) -> Option<Effect> {
    serde_json::from_str::<Query>(raw).ok()?.terms()?;
    Some(Effect::Discovery)
}

pub(super) struct Route {
    plugin: String,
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
    /// A tool that ran in this run stays offered for the next steps.
    fn ran(&self, name: &str) {
        let mut recent = self.remote_recent.lock().unwrap();
        recent.retain(|other| other != name);
        recent.insert(0, name.to_owned());
    }

    /// Whether any connected server's tools can be searched.
    fn searchable(&self) -> bool {
        !self.remote.lock().unwrap().is_empty() || !self.native.lock().unwrap().is_empty()
    }

    pub(super) fn remote_active(&self, name: &str) -> bool {
        name != SEARCH || self.searchable()
    }

    /// The tools of every connected server that match `terms`, best first.
    fn ranked(&self, terms: &[String], limit: usize) -> Vec<(String, f64)> {
        let routes = self.remote.lock().unwrap();
        let native = self.native.lock().unwrap();
        let documents = routes
            .iter()
            .map(|(id, route)| (id.as_str(), &route.document))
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

    pub(super) fn remote_search(self: &Arc<Self>, dispatch: Dispatch) -> Option<DynamicTool> {
        if self.skills.dispatchers.is_empty() && !self.searchable() {
            return None;
        }
        let offer = self.clone();
        Some(DynamicTool::new(
            ToolName::new(SEARCH).expect("stable tool name"),
            "Find tools of the apps connected to this channel. Search by app, operation or capability, in the language of the app, usually English. Use an exact operation name, such as CreateIssue, when you know it. Use a match's callable tool name when it appears on the next turn. Refine the search if none of the matches fits.",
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
        let route = |id: &str| self.remote.lock().unwrap().get(id).cloned();
        let routes: Vec<_> = matches.iter().filter_map(|(id, _)| route(id)).collect();
        let dispatchers: Vec<_> = routes.iter().map(|r| r.dispatcher.as_str()).collect();
        self.authorize(dispatch, &dispatchers).await?;
        let routes = self.remote.lock().unwrap();
        let native = self.native.lock().unwrap();
        let mut selected = self.remote_selected.lock().unwrap();
        remember_matches(&mut selected, &matches);
        let mut found = Vec::new();
        for (id, _) in matches {
            let (app, name) = match (routes.get(&id), native.get(&id)) {
                (Some(route), _) => (&route.plugin, &route.name),
                (None, Some(tool)) => (&tool.display, &tool.name),
                // A refresh removed the tool meanwhile.
                (None, None) => continue,
            };
            if selected.contains_key(&id) {
                found.push(json!({"tool":id,"plugin":app,"name":name}));
            }
        }
        let mut reply = json!({"matches":found,"limit":ACTIVE_LIMIT});
        if found.is_empty() {
            let apps: std::collections::BTreeSet<_> = routes
                .values()
                .map(|route| &route.plugin)
                .chain(native.values().map(|tool| &tool.display))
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
        let mut result: Vec<_> = best_matches(&self.0.remote_selected.lock().unwrap(), limit)
            .into_iter()
            .map(|id| VectorSearchIdResult {
                id,
                score: f64::MAX,
            })
            .collect();
        let words = rank::tokens(&req.query().chars().take(4096).collect::<String>());
        // Tools that already ran keep bounded slots ahead of keyword matches.
        // Only tools in this run's live offer qualify, so a name from the
        // thread is never a grant, and it cannot displace an explicit search.
        {
            let routes = self.0.remote.lock().unwrap();
            let native = self.0.native.lock().unwrap();
            let recent = self.0.remote_recent.lock().unwrap();
            let live = recent
                .iter()
                .map(String::as_str)
                .filter(|id| routes.contains_key(*id) || native.contains_key(*id));
            add_recent(&mut result, limit, live);
        }
        for (id, score) in self.0.ranked(&words, limit) {
            if result.len() >= limit {
                break;
            }
            if !result.iter().any(|item| item.id == id) {
                result.push(VectorSearchIdResult { id, score });
            }
        }
        Ok(result)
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
    for (id, score) in hits {
        let best = selected.entry(id.clone()).or_insert(*score);
        *best = best.max(*score);
    }
    let keep = best_matches(selected, ACTIVE_LIMIT);
    selected.retain(|id, _| keep.contains(id));
}

#[test]
fn an_exact_match_remains_selected_after_another_search() {
    let mut selected = HashMap::new();
    remember_matches(&mut selected, &[("create_issue".into(), 200.0)]);
    let related = (0..ACTIVE_LIMIT)
        .map(|n| (format!("other_{n}"), 4.0))
        .collect::<Vec<_>>();
    remember_matches(&mut selected, &related);
    assert_eq!(best_matches(&selected, 1), ["create_issue"]);
    assert_eq!(selected.len(), ACTIVE_LIMIT);
}

/// Add continuity candidates, most recent first, within the live cap.
fn add_recent<'a>(
    result: &mut Vec<VectorSearchIdResult>,
    limit: usize,
    candidates: impl Iterator<Item = &'a str>,
) {
    let mut added = 0;
    for id in candidates {
        if result.len() >= limit || added == CONTINUITY {
            return;
        }
        if result.iter().any(|item| item.id == id) {
            continue;
        }
        result.push(VectorSearchIdResult {
            id: id.to_owned(),
            score: f64::MAX / 2.0,
        });
        added += 1;
    }
}

#[test]
fn recent_tools_respect_current_offer_and_limits() {
    let mut result = vec![VectorSearchIdResult {
        id: "selected".into(),
        score: f64::MAX,
    }];
    // A revoked or cross-thread hint cannot produce an entry because this
    // input contains only the current live offer with matched host records.
    let ids = ["selected", "a", "a", "b", "c", "d", "e"];
    add_recent(&mut result, 8, ids.into_iter());
    let names: Vec<_> = result.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(names, ["selected", "a", "b", "c", "d"]);
    add_recent(&mut result, 5, ["would_exceed_cap"].into_iter());
    assert_eq!(result.len(), 5);
    let mut small = Vec::new();
    add_recent(&mut small, 2, ids.into_iter());
    assert_eq!(small.len(), 2);
}

#[tokio::test]
async fn native_reads_used_earlier_stay_offered_for_an_unrelated_followup() {
    let offer = Arc::new(Offer::default());
    {
        let mut native = offer.native.lock().unwrap();
        for (id, name) in [
            ("crawl_tool", "crawling_exa"),
            ("search_tool", "web_search_exa"),
            ("code_tool", "get_code_context_exa"),
        ] {
            native.insert(id.into(), Arc::new(native::Native::fixture("Exa", name)));
        }
    }
    // The thread also used a tool that this channel no longer offers.
    *offer.remote_recent.lock().unwrap() = ["search_tool", "removed_tool", "crawl_tool"]
        .map(String::from)
        .to_vec();
    offer
        .remote_selected
        .lock()
        .unwrap()
        .insert("explicit".into(), 1.0);
    let request = |query: &str| {
        VectorSearchRequest::builder()
            .query(query)
            .samples(ACTIVE_LIMIT as u64)
            .build()
    };
    let index = Index(offer.clone());
    let ids =
        |found: Vec<VectorSearchIdResult>| found.into_iter().map(|r| r.id).collect::<Vec<_>>();
    // The explicit selection comes first; both prior reads follow by recency.
    assert_eq!(
        ids(index.top_n_ids(request("and then?")).await.unwrap()),
        ["explicit", "search_tool", "crawl_tool"]
    );
    // BM25 still fills the remaining slots.
    assert_eq!(
        ids(index.top_n_ids(request("code context")).await.unwrap()),
        ["explicit", "search_tool", "crawl_tool", "code_tool"]
    );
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
        used: Vec<String>,
    ) -> Self {
        *offer.remote_recent.lock().unwrap() = used;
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
                .retain(|alias, _| routes.contains_key(alias) || native.contains_key(alias));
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
        if self.offer.get(&alias).is_some() || extra::host_owned(&alias) || memory::owned(&alias) {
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
            if let Some(name) = event.tool_name() {
                self.offer.ran(name);
            }
            self.refresh(false);
        }
        OutcomeAction::proceed()
    }
}
