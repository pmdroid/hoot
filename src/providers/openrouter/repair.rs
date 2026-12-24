use super::*;
use agent::Effect;
use std::collections::{HashMap, HashSet};

pub(super) const MAX_REPAIRS: usize = 2;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Ledger {
    pub(super) calls: usize,
    bounded: HashMap<String, usize>,
    ids: HashSet<String>,
    reads: HashSet<(String, Value)>,
    #[serde(default)]
    refreshable: HashSet<String>,
    #[serde(default)]
    web_search: bool,
    effects: HashSet<Effect>,
    unclassified_local_effect: bool,
    repairs: usize,
    pub provider_reads: usize,
    pub local_calls: usize,
    /// What Rig tells the model for each call of a refused batch.
    #[serde(skip)]
    refused: HashMap<String, String>,
}

pub(super) enum Decision {
    Dispatch,
    /// Nothing runs. The model corrects the batch when there is a rejection,
    /// and otherwise already has every result.
    Refuse(Option<Rejection>),
}

impl Ledger {
    /// Dispatched calls, and whether a dispatched read is named a search.
    pub(super) fn dispatched(&self) -> (usize, bool) {
        (self.provider_reads + self.local_calls, self.web_search)
    }

    pub(super) fn after_wait(&mut self) {
        self.reads
            .retain(|(name, _)| !self.refreshable.contains(name));
        self.refreshable.clear();
    }

    /// The host's answer to a call that must not run.
    pub(super) fn refusal(&mut self, id: &str) -> Option<String> {
        self.refused.remove(id)
    }

    // IDs and call slots are spent even when nothing runs. Only a wholly
    // valid batch can commit read keys or reserve side effects.
    pub fn prepare(
        &mut self,
        batch: &mut Vec<Value>,
        offered: &[&str],
        check: &dyn Fn(&str, &str) -> Option<Effect>,
        limits: Limits,
    ) -> Result<Decision, Rejection> {
        // A model must receive the council's feedback before it can propose
        // a later action; never dispatch a co-batched write ahead of it.
        if batch.len() > 1
            && batch
                .iter()
                .any(|call| call["function"]["name"] == crate::council::TOOL)
        {
            return Err(refuse("council_requires_own_turn"));
        }
        let used = self.calls + batch.len();
        if used > limits.calls {
            return Err(limit(
                "tool_budget",
                "tool_calls",
                used as u64,
                limits.calls as u64,
            ));
        }
        self.calls = used;
        let mut bounded = self.bounded.clone();
        let mut provider_reads = self.provider_reads;
        let mut local_calls = self.local_calls;
        let mut unclassified_local_effect = self.unclassified_local_effect;
        let mut reads = HashSet::new();
        let mut refreshable = HashSet::new();
        let mut effects = HashSet::new();
        let mut fresh = Vec::new();
        let mut causes = Vec::new();
        let mut invalid = None;
        for call in batch.iter() {
            let field = |key: &Value| {
                key.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| refuse("malformed_call"))
            };
            let id = field(&call["id"])?;
            let name = field(&call["function"]["name"])?;
            let raw = field(&call["function"]["arguments"])?;
            if call["type"] != "function"
                || id.is_empty()
                || id.len() > 256
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
            {
                return Err(refuse("malformed_call"));
            }
            if !self.ids.insert(id) {
                return Err(refuse("repeated_call"));
            }
            if !offered.contains(&name.as_str()) {
                return Err(refuse("unknown_tool"));
            }
            let Some(effect) = check(&name, &raw) else {
                let cause = agent::invalid_cause(&name, &raw);
                invalid.get_or_insert(Rejection {
                    tool: Some(name),
                    cause: Some(cause),
                    ..refuse("invalid_arguments")
                });
                causes.push(Some(cause));
                continue;
            };
            let denial = match effect {
                Effect::BlockedBySource => Some("untrusted_source"),
                Effect::BlockedOnResume => Some("approval_followup"),
                _ => None,
            };
            if let Some(cause) = denial {
                invalid.get_or_insert(Rejection {
                    tool: Some(name),
                    cause: Some(cause),
                    ..refuse("policy_denied")
                });
                causes.push(Some(cause));
                continue;
            }
            causes.push(None);
            if let Effect::BoundedLocal(max) = effect {
                // Repeated local operations must recheck authorization before cache access.
                let key = name;
                let count = bounded.entry(key).or_default();
                *count += 1;
                if *count > max {
                    return Err(limit(
                        "tool_budget",
                        "local_calls",
                        *count as u64,
                        max as u64,
                    ));
                }
            } else if matches!(effect, Effect::Read | Effect::Local) {
                // Local includes durable memory changes. Do not let imported
                // references share a run with an unclassified local effect.
                unclassified_local_effect |= effect == Effect::Local && name != "memory_read";
                let args = serde_json::from_str(&raw).map_err(|_| refuse("malformed_call"))?;
                if effect == Effect::Read {
                    refreshable.insert(name.clone());
                }
                let key = (name, args);
                if self.reads.contains(&key) || !reads.insert(key) {
                    continue;
                }
            } else if effect == Effect::Draft {
                // Drafts are previews. The host stages only the first and
                // returns explicit deferred feedback for subsequent proposals.
                effects.insert(effect);
            } else if matches!(effect, Effect::Stage | Effect::Render | Effect::Image) {
                // A mockup is staged and rendered at most twice per run: the
                // first version and one correction. The count is part of the
                // snapshot, so a resumed run cannot start over.
                let count = bounded.entry(name).or_default();
                *count += 1;
                if *count > crate::visuals::MAX_RENDERS as usize {
                    return Err(refuse("repeated_call"));
                }
                effects.insert(effect);
            } else if effect != Effect::Discovery
                && (self.effects.contains(&effect) || !effects.insert(effect))
            {
                return Err(refuse("repeated_call"));
            }
            if effect == Effect::Read {
                provider_reads += 1;
            } else {
                local_calls += 1;
            }
            fresh.push(call.clone());
        }
        // An imported reference and a write-like host effect must never share
        // a model run, including when both are proposed in a parallel batch.
        if bounded.contains_key(agent::LOAD_IMPORTED_SKILL)
            && (unclassified_local_effect
                || self.effects.iter().chain(&effects).any(|effect| {
                    matches!(
                        effect,
                        Effect::Draft | Effect::Stage | Effect::Render | Effect::Image
                    )
                }))
        {
            return Err(refuse("imported_reference_requires_read_only"));
        }
        if let Some(rejection) = invalid {
            if rejection.reason != "policy_denied" {
                if self.repairs == MAX_REPAIRS {
                    return Err(rejection);
                }
                self.repairs += 1;
            }
            self.refuse(batch, causes);
            return Ok(Decision::Refuse(Some(rejection)));
        }
        // Rig already carries completed results. Never send a cached result
        // through a separate path that could bypass the live scope check.
        if fresh.is_empty() {
            self.refuse(batch, causes);
            return Ok(Decision::Refuse(None));
        }
        self.bounded = bounded;
        self.provider_reads = provider_reads;
        self.local_calls = local_calls;
        self.unclassified_local_effect = unclassified_local_effect;
        self.web_search |= refreshable.iter().any(|name| {
            let name = name.to_ascii_lowercase();
            name.contains("web_search") || name.contains("search_web") || name.contains("websearch")
        });
        self.refreshable.extend(refreshable);
        self.reads.extend(reads);
        self.effects.extend(effects);
        *batch = fresh;
        Ok(Decision::Dispatch)
    }

    /// Keep the host's answers for Rig, and strip the arguments, so neither
    /// the conversation nor a later request repeats what was refused.
    fn refuse(&mut self, batch: &mut [Value], causes: Vec<Option<&'static str>>) {
        let reuse = causes.iter().all(Option::is_none);
        for (call, cause) in batch.iter_mut().zip(causes) {
            let id = call["id"].as_str().unwrap_or_default().to_owned();
            let name = call["function"]["name"].take();
            let answer = match cause {
                Some(code @ ("untrusted_source" | "approval_followup")) => {
                    let hint = if code == "untrusted_source" {
                        "This action cannot run with external MCP data. Continue without it. A separate user request is required."
                    } else {
                        "This action is unavailable during an approval follow-up. Continue without it."
                    };
                    json!({"error":"policy_denied","tool":name,"reason":code,"hint":hint,"batch_skipped":true})
                }
                Some(code) => {
                    json!({"error":"invalid_arguments","tool":name,"reason":code,"hint":agent::argument_hint(code),
                    "batch_skipped":true,"retry":"Correct the batch with new call IDs. Nothing ran."})
                }
                None if reuse => {
                    json!({"status":"already_read","hint":"Use the earlier result in this conversation. No new lookup ran."})
                }
                None => {
                    json!({"error":"batch_skipped","hint":"Nothing ran. Resubmit needed calls with new IDs."})
                }
            };
            *call = json!({"type":"function","id":id,"function":{"name":name,"arguments":"{}"}});
            self.refused.insert(id, answer.to_string());
        }
    }
}

/// Calls of a skipped batch stay in the conversation but never ran.
pub(super) fn skipped(messages: &[Value], id: &Value) -> bool {
    messages.iter().any(|m| {
        m["role"] == "tool"
            && &m["tool_call_id"] == id
            && m["content"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .is_some_and(|v| v["batch_skipped"] == true || v["error"] == "batch_skipped")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_batch_loses_its_arguments_and_answers_each_call_once() {
        let mut ledger = Ledger::default();
        let check = |name: &str, _: &str| (name == "good").then_some(Effect::Read);
        let limits = crate::limits::Policy::default().run();
        let call = |id: &str, name: &str| json!({"id":id,"type":"function","extra_content":"PLANTED","function":{"name":name,"arguments":r#"{"a":"PLANTED"}"#}});
        let mut batch = vec![call("a", "good"), call("b", "bad")];
        assert!(matches!(
            ledger.prepare(&mut batch, &["good", "bad"], &check, limits),
            Ok(Decision::Refuse(Some(_)))
        ));
        assert!(!json!(batch).to_string().contains("PLANTED"));
        assert_eq!(batch[1]["function"]["name"], "bad");
        let answers = ["a", "b"].map(|id| ledger.refusal(id).unwrap());
        assert!(answers[0].contains("batch_skipped"));
        assert!(answers[1].contains("invalid_arguments"));
        assert!(ledger.refusal("a").is_none());
        for (id, answer) in ["a", "b"].iter().zip(answers) {
            let messages = [json!({"role":"tool","tool_call_id":id,"content":answer})];
            assert!(skipped(&messages, &json!(id)));
            assert!(!skipped(&messages, &json!("c")));
        }
        assert_eq!(ledger.dispatched().0, 0);
    }

    #[test]
    fn imported_references_and_side_effects_cannot_share_a_run() {
        let load = agent::LOAD_IMPORTED_SKILL;
        let write = "draft";
        let check = |name: &str, _: &str| match name {
            agent::LOAD_IMPORTED_SKILL => Some(Effect::BoundedLocal(3)),
            "draft" => Some(Effect::Draft),
            "memory_write" => Some(Effect::Local),
            _ => None,
        };
        let call = |id: &str, name: &str| json!({"id":id,"type":"function","function":{"name":name,"arguments":"{}"}});
        let limits = crate::limits::Policy::default().run();
        for (first, second) in [
            (load, write),
            (write, load),
            (load, "memory_write"),
            ("memory_write", load),
        ] {
            let mut ledger = Ledger::default();
            let mut parallel = vec![call("a", first), call("b", second)];
            assert!(
                ledger
                    .prepare(
                        &mut parallel,
                        &[load, write, "memory_write"],
                        &check,
                        limits
                    )
                    .is_err()
            );
            assert!(matches!(
                ledger.prepare(
                    &mut vec![call("c", first)],
                    &[load, write, "memory_write"],
                    &check,
                    limits
                ),
                Ok(Decision::Dispatch)
            ));
            assert!(
                ledger
                    .prepare(
                        &mut vec![call("d", second)],
                        &[load, write, "memory_write"],
                        &check,
                        limits
                    )
                    .is_err()
            );
        }
    }

    #[test]
    fn waiting_refreshes_reads_and_preserves_local_writes() {
        let mut ledger = Ledger::default();
        let check = |name: &str, _: &str| {
            Some(if name == "memory_write" {
                Effect::Local
            } else {
                Effect::Read
            })
        };
        let offered = ["slack_search_messages", "memory_write"];
        let limits = crate::limits::Policy::default().run();
        for (turn, expected) in [(0, 2), (1, 0), (2, 1)] {
            if turn == 2 {
                ledger.after_wait();
            }
            let mut batch = offered.iter().map(|name| json!({"id":format!("{turn}_{name}"),"type":"function","function":{"name":name,"arguments":"{}"}})).collect();
            let decision = ledger
                .prepare(&mut batch, &offered, &check, limits)
                .unwrap();
            assert_eq!(matches!(decision, Decision::Dispatch), expected > 0);
            if expected > 0 {
                assert_eq!(batch.len(), expected);
                assert_eq!(batch[0]["function"]["name"], offered[0]);
            }
        }
        assert_eq!(ledger.dispatched(), (3, false));
    }

    #[test]
    fn repairs_and_repeats_charge_their_own_budget() {
        let mut ledger = Ledger::default();
        let call = |id: usize, name: &str| json!({"id":format!("call-{id}"),"type":"function","function":{"name":name,"arguments":"{}"}});
        let limits = crate::limits::Policy::default().run();
        let offered = ["read", "guide"];
        let check = |name: &str, _: &str| match name {
            "guide" => Some(Effect::BoundedLocal(2)),
            "read" => Some(Effect::Read),
            _ => None,
        };
        let mut invalid = vec![call(0, "read"), call(1, "guide")];
        assert!(matches!(
            ledger.prepare(&mut invalid, &offered, &|_, _| None, limits),
            Ok(Decision::Refuse(Some(_)))
        ));
        assert_eq!((ledger.calls, ledger.local_calls), (2, 0));
        let mut batch = vec![call(2, "guide"), call(3, "guide")];
        assert!(matches!(
            ledger.prepare(&mut batch, &offered, &check, limits),
            Ok(Decision::Dispatch)
        ));
        assert_eq!(batch.len(), 2);
        let mut over = vec![call(4, "read"), call(5, "guide")];
        assert!(ledger.prepare(&mut over, &offered, &check, limits).is_err());
        assert_eq!(
            (ledger.calls, ledger.local_calls, ledger.provider_reads),
            (6, 2, 0)
        );
    }
}
