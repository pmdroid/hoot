use super::*;
use agent::Effect;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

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

#[derive(Default)]
pub(super) struct Ledger {
    pub(super) calls: usize,
    pub(super) loads: usize,
    ids: HashSet<String>,
    reads: HashSet<(String, Value)>,
    effects: HashSet<Effect>,
    repairs: usize,
    turns: Vec<Turn>,
}

pub(super) enum Decision {
    Dispatch,
    Retry(Rejection),
    Reuse,
}

impl Ledger {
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
    ) -> Result<Decision, Rejection> {
        let loads = batch.iter().filter(|call| is_load(call)).count();
        let used = self.calls + batch.len() - loads;
        if self.loads + loads > agent::MAX_LOADS {
            return Err(limit(
                "tool_budget",
                "skill_loads",
                (self.loads + loads) as u64,
                agent::MAX_LOADS as u64,
            ));
        }
        if used > agent::MAX_CALLS {
            return Err(limit(
                "tool_budget",
                "tool_calls",
                used as u64,
                agent::MAX_CALLS as u64,
            ));
        }
        self.calls = used;
        self.loads += loads;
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
            // Repeated loads must reach the live scope check before the
            // per-run cache can acknowledge an earlier delivery.
            if is_load(call) {
                fresh.push(call.clone());
                continue;
            }
            if effect == Effect::Read {
                let args = serde_json::from_str(&raw).map_err(|_| refuse("malformed_call"))?;
                let key = (name, args);
                if self.reads.contains(&key) || !reads.insert(key) {
                    continue;
                }
            } else if self.effects.contains(&effect) || !effects.insert(effect) {
                return Err(refuse("repeated_call"));
            }
            fresh.push(call.clone());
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
        for (id, name) in [("a", agent::DISCOVER), ("b", "selected")] {
            let mut batch =
                vec![json!({"id":id,"type":"function","function":{"name":name,"arguments":"{}"}})];
            assert!(matches!(
                ledger.prepare(&mut batch, &[name], &check, &mut messages),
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
                .prepare(&mut stale, &[agent::DISCOVER], &check, &mut messages)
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
    fn repairs_and_repeats_charge_their_own_budget() {
        let mut ledger = Ledger::default();
        let mut messages = json!([]);
        let call = |id: usize, name: &str| json!({"id":format!("call-{id}"),"type":"function","function":{"name":name,"arguments":"{}"}});
        let offered = ["read", agent::LOAD_SKILL];
        let mut invalid = vec![call(0, "read"), call(1, agent::LOAD_SKILL)];
        assert!(matches!(
            ledger.prepare(&mut invalid, &offered, &|_, _| None, &mut messages),
            Ok(Decision::Retry(_))
        ));
        assert_eq!((ledger.calls, ledger.loads), (1, 1));
        let check = |_: &str, _: &str| Some(Effect::Read);
        let mut batch: Vec<_> = (1..agent::MAX_LOADS)
            .map(|i| call(i + 1, agent::LOAD_SKILL))
            .collect();
        assert!(matches!(
            ledger.prepare(&mut batch, &offered, &check, &mut messages),
            Ok(Decision::Dispatch)
        ));
        assert_eq!(batch.len(), agent::MAX_LOADS - 1);
        assert!(
            ledger
                .prepare(
                    &mut vec![call(99, agent::LOAD_SKILL)],
                    &offered,
                    &check,
                    &mut messages
                )
                .is_err()
        );
        assert!(matches!(
            ledger.prepare(
                &mut vec![call(100, "read")],
                &offered,
                &check,
                &mut messages
            ),
            Ok(Decision::Dispatch)
        ));
        assert_eq!((ledger.calls, ledger.loads), (2, agent::MAX_LOADS));
    }
}
