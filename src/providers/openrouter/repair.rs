use super::*;
use agent::Effect;
use std::collections::{HashMap, HashSet};

pub(super) const MAX_REPAIRS: usize = 10;
/// Image calls one run may make. The host answers the second with data.
const IMAGE_CALLS: usize = 2;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Ledger {
    pub(super) calls: usize,
    bounded: HashMap<String, usize>,
    ids: HashSet<String>,
    reads: HashSet<(String, Value)>,
    #[serde(default)]
    refreshable: HashSet<String>,
    #[serde(default)]
    discovery: usize,
    effects: HashSet<Effect>,
    unclassified_local_effect: bool,
    repairs: usize,
    // Ignore fresh call IDs when recognizing the same unproductive retry.
    #[serde(default)]
    last_refusal: Option<u64>,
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
    /// Dispatched calls that ran an operation. Discovery only lists tools.
    pub(super) fn dispatched(&self) -> usize {
        (self.provider_reads + self.local_calls).saturating_sub(self.discovery)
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

    // IDs are spent even when nothing runs. Only a wholly
    // valid batch can commit read keys or reserve side effects.
    pub fn prepare(
        &mut self,
        batch: &mut Vec<Value>,
        offered: &[&str],
        check: &dyn Fn(&str, &str) -> Option<Effect>,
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
        self.calls += batch.len();
        let mut bounded = self.bounded.clone();
        let mut provider_reads = self.provider_reads;
        let mut local_calls = self.local_calls;
        let mut discovery = self.discovery;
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
                    *causes.last_mut().unwrap() = Some("operation_limit");
                    invalid.get_or_insert(refuse("policy_denied"));
                }
            } else if matches!(effect, Effect::Read | Effect::Local) {
                // Local includes durable memory changes. Do not let imported
                // references share a run with an unclassified local effect.
                unclassified_local_effect |= effect == Effect::Local;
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
                if name != crate::proposals::TOOL {
                    effects.insert(effect);
                }
            } else if effect == Effect::Image {
                // A picture is asked for at most twice per run; the host
                // answers a second call with data. The count is part of the
                // snapshot, so a resumed run cannot start over.
                let count = bounded.entry(name).or_default();
                *count += 1;
                if *count > IMAGE_CALLS {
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
                discovery += usize::from(effect == Effect::Discovery);
            }
            fresh.push(call.clone());
        }
        // An imported reference and a write-like host effect must never share
        // a model run, including when both are proposed in a parallel batch.
        if bounded.contains_key(agent::LOAD_IMPORTED_SKILL)
            && (unclassified_local_effect
                || self
                    .effects
                    .iter()
                    .chain(&effects)
                    .any(|effect| matches!(effect, Effect::Draft | Effect::Image)))
        {
            return Err(refuse("imported_reference_requires_read_only"));
        }
        if (fresh.is_empty() && invalid.is_none())
            || invalid
                .as_ref()
                .is_some_and(|r| r.reason == "policy_denied")
        {
            use std::hash::{Hash, Hasher};
            let mut fingerprint = std::hash::DefaultHasher::new();
            for (call, cause) in batch.iter().zip(&causes) {
                let function = &call["function"];
                function["name"].hash(&mut fingerprint);
                let args = function["arguments"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok());
                args.hash(&mut fingerprint);
                cause.hash(&mut fingerprint);
            }
            let key = fingerprint.finish();
            if self.last_refusal.replace(key) == Some(key) {
                return Err(refuse("repeated_call"));
            }
        } else {
            self.last_refusal = None;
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
        self.discovery = discovery;
        self.unclassified_local_effect = unclassified_local_effect;
        self.refreshable.extend(refreshable);
        self.reads.extend(reads);
        self.effects.extend(effects);
        *batch = fresh;
        self.repairs = 0;
        Ok(Decision::Dispatch)
    }

    pub fn explain(&mut self, id: &str, problems: &str) {
        let Some(answer) = self.refused.get_mut(id) else {
            return;
        };
        let Ok(mut data) = serde_json::from_str::<Value>(answer) else {
            return;
        };
        if data["error"] == "invalid_arguments" {
            data["problems"] = json!(problems);
            *answer = data.to_string();
        }
    }

    /// Keep the host's answers for Rig, and strip the arguments, so neither
    /// the conversation nor a later request repeats what was refused.
    fn refuse(&mut self, batch: &mut [Value], causes: Vec<Option<&'static str>>) {
        let reuse = causes.iter().all(Option::is_none);
        for (call, cause) in batch.iter_mut().zip(causes) {
            let id = call["id"].as_str().unwrap_or_default().to_owned();
            let name = call["function"]["name"].take();
            let answer = match cause {
                Some("operation_limit") => {
                    json!({"error":"operation_limit","tool":name,"hint":"This operation reached its safety limit. Nothing ran. Continue with other available tools.","batch_skipped":true})
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_batch_loses_its_arguments_and_answers_each_call_once() {
        let mut ledger = Ledger::default();
        let check = |name: &str, _: &str| (name == "good").then_some(Effect::Read);
        let call = |id: &str, name: &str| json!({"id":id,"type":"function","extra_content":"PLANTED","function":{"name":name,"arguments":r#"{"a":"PLANTED"}"#}});
        let mut batch = vec![call("a", "good"), call("b", "bad")];
        assert!(matches!(
            ledger.prepare(&mut batch, &["good", "bad"], &check),
            Ok(Decision::Refuse(Some(_)))
        ));
        assert!(!json!(batch).to_string().contains("PLANTED"));
        assert_eq!(batch[1]["function"]["name"], "bad");
        let answers = ["a", "b"].map(|id| ledger.refusal(id).unwrap());
        assert!(answers[0].contains("batch_skipped"));
        assert!(answers[1].contains("invalid_arguments"));
        assert!(ledger.refusal("a").is_none());
        assert_eq!(ledger.dispatched(), 0);
    }

    #[test]
    fn a_dispatched_batch_restores_the_repair_budget() {
        let mut ledger = Ledger::default();
        let check = |name: &str, raw: &str| (name == "read" && raw != "{}").then_some(Effect::Read);
        for (id, args) in ["{}", "{}", r#"{"n":1}"#, "{}", "{}"].iter().enumerate() {
            let mut batch = vec![json!({"id":format!("call-{id}"),"type":"function",
                "function":{"name":"read","arguments":args}})];
            assert!(ledger.prepare(&mut batch, &["read"], &check).is_ok());
        }
    }

    #[test]
    fn a_pull_request_can_follow_an_imported_reference() {
        let load = agent::LOAD_IMPORTED_SKILL;
        let open = crate::proposals::TOOL;
        let check = |name: &str, _: &str| {
            Some(if name == agent::LOAD_IMPORTED_SKILL {
                Effect::BoundedLocal(3)
            } else {
                Effect::Draft
            })
        };
        let call = |id: &str, name: &str| json!({"id":id,"type":"function","function":{"name":name,"arguments":"{}"}});
        let mut ledger = Ledger::default();
        for (id, name) in [("a", load), ("b", open)] {
            assert!(matches!(
                ledger.prepare(&mut vec![call(id, name)], &[load, open], &check),
                Ok(Decision::Dispatch)
            ));
        }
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
                    .prepare(&mut parallel, &[load, write, "memory_write"], &check)
                    .is_err()
            );
            assert!(matches!(
                ledger.prepare(
                    &mut vec![call("c", first)],
                    &[load, write, "memory_write"],
                    &check
                ),
                Ok(Decision::Dispatch)
            ));
            assert!(
                ledger
                    .prepare(
                        &mut vec![call("d", second)],
                        &[load, write, "memory_write"],
                        &check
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
        for (turn, expected) in [(0, 2), (1, 0), (2, 1)] {
            if turn == 2 {
                ledger.after_wait();
            }
            let mut batch = offered.iter().map(|name| json!({"id":format!("{turn}_{name}"),"type":"function","function":{"name":name,"arguments":"{}"}})).collect();
            let decision = ledger.prepare(&mut batch, &offered, &check).unwrap();
            assert_eq!(matches!(decision, Decision::Dispatch), expected > 0);
            if expected > 0 {
                assert_eq!(batch.len(), expected);
                assert_eq!(batch[0]["function"]["name"], offered[0]);
            }
        }
        assert_eq!(ledger.dispatched(), 3);
    }

    #[test]
    fn repairs_and_repeats_charge_their_own_budget() {
        let mut ledger = Ledger::default();
        let call = |id: usize, name: &str| json!({"id":format!("call-{id}"),"type":"function","function":{"name":name,"arguments":"{}"}});
        let offered = ["read", "guide"];
        let check = |name: &str, _: &str| match name {
            "guide" => Some(Effect::BoundedLocal(2)),
            "read" => Some(Effect::Read),
            _ => None,
        };
        let mut invalid = vec![call(0, "read"), call(1, "guide")];
        assert!(matches!(
            ledger.prepare(&mut invalid, &offered, &|_, _| None),
            Ok(Decision::Refuse(Some(_)))
        ));
        assert_eq!((ledger.calls, ledger.local_calls), (2, 0));
        let mut batch = vec![call(2, "guide"), call(3, "guide")];
        assert!(matches!(
            ledger.prepare(&mut batch, &offered, &check),
            Ok(Decision::Dispatch)
        ));
        assert_eq!(batch.len(), 2);
        let mut over = vec![call(4, "read"), call(5, "guide")];
        assert!(matches!(
            ledger.prepare(&mut over, &offered, &check),
            Ok(Decision::Refuse(Some(_)))
        ));
        assert_eq!(
            (ledger.calls, ledger.local_calls, ledger.provider_reads),
            (6, 2, 0)
        );
    }

    #[test]
    fn repeat_denials_close_only_until_new_evidence() {
        let mut ledger = Ledger::default();
        let check = |name: &str, _: &str| {
            Some(if name == "read" {
                Effect::Read
            } else {
                Effect::BlockedBySource
            })
        };
        let mut attempt = |id, name| {
            ledger.prepare(
                &mut vec![
                    json!({"id":id,"type":"function","function":{"name":name,"arguments":"{}"}}),
                ],
                &["read", "write"],
                &check,
            )
        };
        assert!(matches!(attempt("1", "write"), Ok(Decision::Refuse(_))));
        assert!(matches!(attempt("2", "read"), Ok(Decision::Dispatch)));
        assert!(matches!(attempt("3", "write"), Ok(Decision::Refuse(_))));
        assert!(matches!(
            attempt("4", "write"),
            Err(Rejection {
                reason: "repeated_call",
                ..
            })
        ));
    }

    #[test]
    fn discovery_is_accounted_but_is_not_an_operation() {
        let mut ledger = Ledger::default();
        let check = |name: &str, _: &str| {
            Some(match name {
                "tool_search" => Effect::Discovery,
                "web_search_demo" => Effect::Local,
                _ => Effect::Read,
            })
        };
        let offered = ["tool_search", "web_search_exa", "web_search_demo"];
        let call = |id: &str, name: &str| json!({"id":id,"type":"function","function":{"name":name,"arguments":"{}"}});
        let mut batch = vec![call("a", "tool_search"), call("b", "tool_search")];
        assert!(matches!(
            ledger.prepare(&mut batch, &offered, &check),
            Ok(Decision::Dispatch)
        ));
        assert_eq!(
            (ledger.calls, ledger.local_calls, ledger.dispatched()),
            (2, 2, 0)
        );
        for (id, name) in [("c", "web_search_exa"), ("d", "web_search_demo")] {
            let mut batch = vec![call(id, name)];
            assert!(matches!(
                ledger.prepare(&mut batch, &offered, &check),
                Ok(Decision::Dispatch)
            ));
        }
        assert_eq!((ledger.provider_reads, ledger.local_calls), (1, 3));
        assert_eq!(ledger.dispatched(), 2);
        let mut stored = serde_json::to_value(&ledger).unwrap();
        stored["web_search"] = json!(true);
        stored.as_object_mut().unwrap().remove("discovery");
        let restored: Ledger = serde_json::from_value(stored).unwrap();
        assert_eq!(restored.dispatched(), 4);
    }
}
