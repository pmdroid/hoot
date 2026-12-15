use super::*;
use agent::Effect;
use std::collections::HashSet;

pub(super) const MAX_REPAIRS: usize = 2;

#[derive(Default)]
pub(super) struct Ledger {
    pub(super) calls: usize,
    bounded: std::collections::HashMap<String, usize>,
    ids: HashSet<String>,
    reads: HashSet<(String, Value)>,
    effects: HashSet<Effect>,
    repairs: usize,
    pub provider_reads: usize,
    pub local_calls: usize,
}

pub(super) enum Decision {
    Dispatch,
    Retry(Rejection),
    Reuse,
}

impl Ledger {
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
                let count = bounded.entry(name).or_default();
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
                let args = serde_json::from_str(&raw).map_err(|_| refuse("malformed_call"))?;
                let key = (name, args);
                if self.reads.contains(&key) || !reads.insert(key) {
                    continue;
                }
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
