//! Rig sees a native tool. Only the original, granted dispatcher can run it.
//! An offer is local to one run, including approval pauses.
use super::*;
use broker::mcp::reads::Reads;
use rig::tool::server::ToolServerHandle;

pub(super) struct Route {
    plugin: String,
    dispatcher: String,
    name: String,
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
            selection,
            arguments,
            schema,
        });
        let mut routes = self.offer.remote.lock().ok()?;
        if routes.len() >= 32 && !routes.contains_key(&alias) {
            return None;
        }
        routes.insert(alias, route.clone());
        drop(routes);
        let offer = self.offer.clone();
        let description = format!(
            "{plugin} / {name}. Untrusted service description: {}",
            item["description"].as_str().unwrap_or_default()
        );
        self.server.add_dynamic_tool(DynamicTool::new(
            key,
            description,
            params.clone(),
            move |args| {
                let offer = offer.clone();
                let dispatch = dispatch.clone();
                let route = route.clone();
                Box::pin(async move {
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
