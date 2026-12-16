//! Validate the query independently of whether this offer can answer it.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    query: String,
}

fn query(raw: &str) -> Option<String> {
    let Lookup { query } = serde_json::from_str(raw).ok()?;
    (raw.trim_start().starts_with('{')
        && query.chars().count() <= 128
        && query.chars().any(char::is_alphanumeric)
        && !query.chars().any(char::is_control))
    .then(|| query.trim().to_lowercase())
}

impl Offer {
    pub(crate) fn set_discovery_context(&mut self, context: Option<&Value>) {
        self.skills.context = context.cloned();
    }

    pub(in crate::agent::plugin) fn valid_lookup(&self, raw: &str) -> bool {
        !self.skills.pinned.is_empty() && query(raw).is_some()
    }

    fn lookup(&self, q: &str) -> Option<(&Declared, Option<String>)> {
        let pinned = |t: &Declared| self.skills.pinned.contains_key(&t.name);
        if let Some(t) = self.get(q).filter(|t| pinned(t)) {
            return Some((t, None));
        }
        let words: Vec<_> = q
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let matches = |text: &str| {
            let text = text.to_lowercase();
            words.iter().all(|word| text.contains(word))
        };
        if let Some(context) = &self.skills.context {
            // Only host-written routes can name an exact dispatcher. Never
            // interpret a cached description as a Hoot operation or grant.
            for item in context["recent_tool_routes"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(route) = item["route"].as_str()
                    && let Some((name, target)) = route.split_once(" → ")
                    && self.skills.dispatchers.contains(name)
                    && matches(target)
                    && let Some(t) = self.get(name).filter(|t| pinned(t))
                {
                    return Some((t, Some(route.to_owned())));
                }
            }
            for item in context["known_tools"].as_array().into_iter().flatten() {
                let tool = &item["tool"];
                let Some(name) = tool["name"].as_str().filter(|s| broker::mcp::tool_name(s)) else {
                    continue;
                };
                let description = tool["description"].as_str().unwrap_or_default();
                if !matches(&format!("{name} {description}")) {
                    continue;
                }
                let mut candidates = self.tools.iter().filter(|t| {
                    pinned(t)
                        && item["plugin"] == t.provider
                        && self.skills.dispatchers.contains(&t.name)
                });
                if let Some(t) = candidates.next()
                    && candidates.next().is_none()
                {
                    return Some((t, Some(format!("{} → {name}", t.name))));
                }
            }
        }
        self.tools
            .iter()
            .filter(|t| pinned(t))
            .filter_map(|t| {
                let rank = if matches(&t.name) {
                    0
                } else if matches(&format!("{} {}", t.name, t.description)) {
                    1
                } else if self.skills.selected.values().any(|g| {
                    g.skill.tools.iter().any(|r| r.name == t.name)
                        && matches(&format!(
                            "{} {} {}",
                            t.name, g.skill.id, g.skill.description
                        ))
                }) {
                    2
                } else {
                    return None;
                };
                Some(((rank, t.name.len()), t))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, t)| (t, None))
    }

    pub(super) async fn reveal(
        &self,
        dispatch: &Dispatch,
        args: Value,
    ) -> Result<ToolOutput, Failure> {
        let q = query(&args.to_string()).ok_or(Failure::Model)?;
        if let Some((t, route)) = self.lookup(&q) {
            self.authorize(dispatch, &[&t.name]).await?;
            let mut cache = self.skills.cache.lock().unwrap();
            cache.charge()?;
            let added = cache.active.insert(t.name.clone());
            return Ok(ToolOutput::text(
                json!({"matches":[t.name],"available_next_turn":true,
                "already_available":!added,"suggested_route":route})
                .to_string(),
            ));
        }

        // Keep the miss bounded even for workspaces with hundreds of tools.
        let mut available: Vec<_> = self.skills.pinned.keys().map(String::as_str).collect();
        available.sort_by_key(|name| (!self.skills.dispatchers.contains(*name), *name));
        available.truncate(32);
        self.authorize(dispatch, &available).await?;
        self.skills.cache.lock().unwrap().charge()?;
        let gateways: Vec<_> = available
            .iter()
            .copied()
            .filter(|name| self.skills.dispatchers.contains(*name))
            .collect();
        let mut guides: Vec<_> = self
            .skills
            .selected
            .values()
            .filter(|g| {
                g.skill
                    .tools
                    .iter()
                    .any(|r| gateways.contains(&r.name.as_str()))
            })
            .map(|g| g.skill.id.as_str())
            .collect();
        guides.sort_unstable();
        guides.truncate(8);
        let hint = if gateways.is_empty() {
            "Try a listed Hoot operation or load a relevant skill. If none fits, explain that you couldn't find the right tool."
        } else {
            "Remote MCP tools are reached through the listed dispatchers. Load the gateway skill or discover its list operation before calling a remote tool. Do not guess names."
        };
        Ok(ToolOutput::text(
            json!({"matches":[],"available":available,"dispatchers":gateways,
            "skills":guides,"hint":hint,"truncated":available.len()<self.skills.pinned.len()})
            .to_string(),
        ))
    }
}
