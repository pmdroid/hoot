use super::*;
use agent::Effect;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[derive(serde::Serialize, serde::Deserialize)]
struct Turn {
    offered: HashSet<String>,
    calls: Vec<[u8; 32]>,
}

fn fingerprint(call: &Value) -> Option<[u8; 32]> {
    let f = &call["function"];
    let args: Value = serde_json::from_str(f["arguments"].as_str()?).ok()?;
    let fields = (&call["id"], &call["type"], &f["name"], args);
    Some(Sha256::digest(serde_json::to_vec(&fields).ok()?).into())
}

pub(super) const MAX_REPAIRS: usize = 2;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Ledger {
    pub(super) calls: usize,
    bounded: std::collections::HashMap<String, usize>,
    ids: HashSet<String>,
    reads: HashSet<(String, Value)>,
    effects: HashSet<Effect>,
    #[serde(default)]
    unclassified_local_effect: bool,
    repairs: usize,
    pub provider_reads: usize,
    pub local_calls: usize,
    turns: Vec<Turn>,
}

pub(super) enum Decision {
    Dispatch,
    Retry(Rejection),
    Reuse,
}

impl Ledger {
    /// Dispatched calls, and whether a dispatched read is named a search.
    pub(super) fn dispatched(&self) -> (usize, bool) {
        let search = self
            .reads
            .iter()
            .any(|(name, _)| name.to_ascii_lowercase().contains("search"));
        (self.provider_reads + self.local_calls, search)
    }

    // Only dispatched batches enter Rig history. Repair feedback and reuse
    // are local to one exchange and their IDs remain spent.
    pub(super) fn matches_history(&self, messages: &Value) -> bool {
        let mut turns = self.turns.iter();
        for message in messages.as_array().into_iter().flatten() {
            let Some(batch) = message["tool_calls"].as_array().filter(|b| !b.is_empty()) else {
                continue;
            };
            let Some(turn) = turns.next() else {
                return false;
            };
            if message["role"] != "assistant"
                || batch.len() != turn.calls.len()
                || !batch.iter().zip(&turn.calls).all(|(call, digest)| {
                    call["function"]["name"]
                        .as_str()
                        .is_some_and(|n| turn.offered.contains(n))
                        && fingerprint(call).as_ref() == Some(digest)
                })
            {
                return false;
            }
        }
        turns.next().is_none()
    }

    // IDs and call slots are spent even when nothing runs. Only a wholly
    // valid batch can commit read keys or reserve side effects.
    pub fn prepare(
        &mut self,
        batch: &mut Vec<Value>,
        offered: &[&str],
        check: &dyn Fn(&str, &str) -> Option<Effect>,
        messages: &mut Value,
        limits: Limits,
    ) -> Result<Decision, Rejection> {
        // A model must receive the advisory review before it can propose
        // a later action; never dispatch a co-batched write ahead of it.
        if batch.len() > 1
            && batch
                .iter()
                .any(|call| call["function"]["name"] == crate::review::TOOL)
        {
            return Err(refuse("review_requires_own_turn"));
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
            } else if self.effects.contains(&effect) || !effects.insert(effect) {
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
            if self.repairs == MAX_REPAIRS {
                return Err(rejection);
            }
            self.repairs += 1;
            feedback(messages, batch, causes)?;
            return Ok(Decision::Retry(rejection));
        }
        // Rig already carries completed results. Never send a cached result
        // through a separate path that could bypass the live scope check.
        if fresh.is_empty() {
            feedback(messages, batch, causes)?;
            return Ok(Decision::Reuse);
        }
        for (name, used, max) in [
            ("provider_reads", provider_reads, limits.reads),
            ("local_calls", local_calls, limits.local),
        ] {
            if used > max {
                return Err(limit("tool_budget", name, used as u64, max as u64));
            }
        }
        self.bounded = bounded;
        self.provider_reads = provider_reads;
        self.local_calls = local_calls;
        self.unclassified_local_effect = unclassified_local_effect;
        self.turns.push(Turn {
            offered: offered.iter().map(|n| (*n).to_owned()).collect(),
            calls: fresh
                .iter()
                .map(fingerprint)
                .collect::<Option<_>>()
                .ok_or_else(|| refuse("malformed_call"))?,
        });
        self.reads.extend(reads);
        self.effects.extend(effects);
        *batch = fresh;
        Ok(Decision::Dispatch)
    }
}

fn feedback(
    messages: &mut Value,
    batch: &[Value],
    causes: Vec<Option<&'static str>>,
) -> Result<(), Rejection> {
    let history = messages
        .as_array_mut()
        .ok_or_else(|| refuse("malformed_call"))?;
    // Rebuild both sides from an allowlist. Even assistant prose, reasoning
    // and provider metadata can contain the rejected arguments.
    let reuse = causes.iter().all(Option::is_none);
    let mut calls = Vec::new();
    let mut results = Vec::new();
    for (call, cause) in batch.iter().zip(causes) {
        let id = &call["id"];
        let name = &call["function"]["name"];
        calls.push(json!({"type":"function","id":id,"function":{"name":name,"arguments":"{}"}}));
        let content = match cause {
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
        results.push(json!({"role":"tool","tool_call_id":id,"content":content.to_string()}));
    }
    history.push(json!({"role":"assistant","content":null,"tool_calls":calls}));
    history.extend(results);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_bound_to_the_original_batch_even_after_the_offer_changes() {
        let mut ledger = Ledger::default();
        let mut messages = json!([]);
        let check = |_: &str, _: &str| Some(Effect::Read);
        let limits = crate::limits::Policy::default().resolve("quick");
        for (id, name) in [("a", agent::LOAD_SKILL), ("b", "selected")] {
            let mut batch =
                vec![json!({"id":id,"type":"function","function":{"name":name,"arguments":"{}"}})];
            assert!(matches!(
                ledger.prepare(&mut batch, &[name], &check, &mut messages, limits),
                Ok(Decision::Dispatch)
            ));
            messages
                .as_array_mut()
                .unwrap()
                .push(json!({"role":"assistant","tool_calls":batch}));
            assert!(ledger.matches_history(&messages));
        }
        let mut stale = messages[0]["tool_calls"].as_array().unwrap().clone();
        assert!(
            ledger
                .prepare(
                    &mut stale,
                    &[agent::LOAD_SKILL],
                    &check,
                    &mut messages,
                    limits
                )
                .is_err()
        );
        for (key, value) in [("name", "selected"), ("arguments", r#"{"changed":true}"#)] {
            let mut altered = messages.clone();
            altered[0]["tool_calls"][0]["function"][key] = json!(value);
            assert!(!ledger.matches_history(&altered));
        }
        assert!(!ledger.matches_history(&json!([messages[1]])));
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
        let limits = crate::limits::Policy::default().resolve("quick");
        for (first, second) in [
            (load, write),
            (write, load),
            (load, "memory_write"),
            ("memory_write", load),
        ] {
            let mut ledger = Ledger::default();
            let mut messages = json!([]);
            let mut parallel = vec![call("a", first), call("b", second)];
            assert!(
                ledger
                    .prepare(
                        &mut parallel,
                        &[load, write, "memory_write"],
                        &check,
                        &mut messages,
                        limits
                    )
                    .is_err()
            );
            assert!(matches!(
                ledger.prepare(
                    &mut vec![call("c", first)],
                    &[load, write, "memory_write"],
                    &check,
                    &mut messages,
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
                        &mut messages,
                        limits
                    )
                    .is_err()
            );
        }
    }

    #[test]
    fn repairs_and_repeats_charge_their_own_budget() {
        let mut ledger = Ledger::default();
        let mut messages = json!([]);
        let call = |id: usize, name: &str| json!({"id":format!("call-{id}"),"type":"function","function":{"name":name,"arguments":"{}"}});
        let limits = crate::limits::Policy::default().resolve("quick");
        let offered = ["read", "guide"];
        let check = |name: &str, _: &str| match name {
            "guide" => Some(Effect::BoundedLocal(2)),
            "read" => Some(Effect::Read),
            _ => None,
        };
        let mut invalid = vec![call(0, "read"), call(1, "guide")];
        assert!(matches!(
            ledger.prepare(&mut invalid, &offered, &|_, _| None, &mut messages, limits),
            Ok(Decision::Retry(_))
        ));
        assert_eq!((ledger.calls, ledger.local_calls), (2, 0));
        let mut batch = vec![call(2, "guide"), call(3, "guide")];
        assert!(matches!(
            ledger.prepare(&mut batch, &offered, &check, &mut messages, limits),
            Ok(Decision::Dispatch)
        ));
        assert_eq!(batch.len(), 2);
        let mut over = vec![call(4, "read"), call(5, "guide")];
        assert!(
            ledger
                .prepare(&mut over, &offered, &check, &mut messages, limits)
                .is_err()
        );
        assert_eq!(
            (ledger.calls, ledger.local_calls, ledger.provider_reads),
            (6, 2, 0)
        );
    }
}
