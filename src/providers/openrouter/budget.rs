use super::*;
use agent::Gap;
use std::{sync::Mutex, time::Duration};
use tokio::time::{Instant, timeout_at};

const REQUESTS: usize = agent::MAX_CALLS + 1;
const FINAL_TIME: Duration = Duration::from_secs(13);
const HEADROOM: usize = 4096;
pub(super) const PER_REQUEST: u64 = 720_000;
const RUN_MICROS: u64 = REQUESTS as u64 * PER_REQUEST;
// Budget one input token per serialized byte for the compact final request.
// Escaping is measured on the wire, including for non-ASCII tool results.
const FINAL_BYTES: usize =
    ((PER_REQUEST - MAX_OUTPUT * OUTPUT_USD_PER_MILLION) / PROMPT_USD_PER_MILLION) as usize;

#[derive(Default)]
struct State {
    ledger: repair::Ledger,
    requests: usize,
    batches: usize,
    spent_micros: u64,
    results: Vec<(String, String)>,
    failed_reads: Vec<String>,
    empty: bool,
    gap: Option<&'static str>,
}

pub(crate) struct Budget {
    state: Mutex<State>,
    deadline: Instant,
    pub(super) tools: bool,
    stats: Arc<agent::Stats>,
    pub(crate) recall: Option<Arc<(crate::App, crate::Job)>>,
}

impl Budget {
    pub fn new(deadline: Instant, tools: bool, stats: Arc<agent::Stats>) -> Self {
        Self {
            state: Mutex::default(),
            recall: None,
            deadline,
            tools,
            stats,
        }
    }

    pub fn cutoff(&self) -> Instant {
        if self.tools {
            self.deadline - FINAL_TIME
        } else {
            self.deadline
        }
    }

    pub fn record(&self, name: &str, result: String) {
        let mut state = self.state.lock().unwrap();
        let Ok(data) = serde_json::from_str::<Value>(&result) else {
            // Plain-text notices (including drafts) are not observations.
            return;
        };
        if data["operation_failed"] == true {
            state.failed_reads.push(name.to_owned());
            return;
        }
        if name.starts_with("artifact_") || data.get("clarification").is_some() {
            return;
        }
        state.empty |= crate::diag::Shape::of(&data).outcome() == "empty";
        state.results.push((name.into(), result));
    }

    pub fn gap(&self) -> Option<Gap> {
        let state = self.state.lock().unwrap();
        state
            .gap
            .map(Gap::stopped)
            .or_else(|| state.empty.then_some(Gap::Empty))
    }

    pub fn stop(&self, reason: &'static str) {
        self.state.lock().unwrap().gap = Some(reason);
    }

    // Debit a full generation before dispatch, including retries. Only a
    // validated usage report can release the unused portion.
    fn reserve(&self, body: &mut Value, final_round: bool) -> Result<usize, &'static str> {
        let mut state = self.state.lock().unwrap();
        let left = REQUESTS - state.requests;
        let calls = agent::MAX_CALLS - state.ledger.calls;
        let micros = RUN_MICROS.saturating_sub(state.spent_micros);
        let reserve = usize::from(self.tools && !final_round);
        let time = self.deadline.saturating_duration_since(Instant::now());
        if time <= FINAL_TIME * reserve as u32 {
            return Err("deadline");
        }
        if reserve > 0 && calls == 0 {
            self.stats.exhausted(
                "tool_calls",
                state.ledger.calls as u64,
                agent::MAX_CALLS as u64,
                "synthesizing",
            );
            return Err("call_limit");
        }
        if left <= reserve {
            self.stats.exhausted(
                "model_requests",
                state.requests as u64,
                REQUESTS as u64,
                "synthesizing",
            );
            return Err("request_limit");
        }
        if micros < PER_REQUEST * (1 + reserve as u64) {
            return Err("cost_limit");
        }

        let size = body.to_string().len();
        let cap = if final_round {
            FINAL_BYTES
        } else {
            REQUEST_CAP - HEADROOM * reserve
        };
        if size + 256 > cap {
            return Err("context_limit");
        }
        let available = if reserve > 0 { calls } else { 0 };
        let load_report = if reserve > 0
            && body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(is_load))
        {
            format!(
                "{} separate discovery or skill loads, ",
                agent::MAX_LOADS - state.ledger.loads
            )
        } else {
            String::new()
        };
        let prompt = &mut body["messages"][0]["content"];
        let report = format!(
            "Remaining budget including this request: {available} tool calls, {load_report}{left} model requests, {} s, {} request bytes free, {micros} micro-USD. Never repeat identical calls.",
            time.as_secs(),
            cap - size - 256
        );
        match prompt {
            Value::Array(parts) => parts.push(json!({"type":"text","text":report})),
            Value::String(text) => {
                text.push('\n');
                text.push_str(&report);
            }
            _ => return Err("invalid_prompt"),
        }
        state.requests += 1;
        state.spent_micros += PER_REQUEST;
        Ok(left - 1)
    }

    pub(super) async fn exchange<F, M>(
        &self,
        mut body: Value,
        model: Arc<str>,
        send: &F,
        check: &(dyn Fn(&str, &str) -> Option<agent::Effect> + Sync),
        final_round: bool,
    ) -> Result<Value, Failure>
    where
        F: Fn(Value) -> M,
        M: Future<Output = Result<Value, Failure>>,
    {
        if !final_round
            && !self
                .state
                .lock()
                .unwrap()
                .ledger
                .matches_history(&body["messages"])
        {
            return Err(Failure::Model);
        }
        if !final_round && let Some(scope) = &self.recall {
            let cap = REQUEST_CAP - HEADROOM * usize::from(self.tools) - 256;
            if body.to_string().len() > cap
                && let Some(tools) = body["tools"].as_array_mut()
            {
                tools.retain(|t| {
                    !t["function"]["name"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("memory_"))
                });
            }
            crate::recall::attach(&scope.0, &scope.1, &mut body, cap).await;
        }
        // Registered tool names from Rig's request, never model text.
        let tools = body["tools"].clone();
        let offered: Vec<&str> = tools
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();

        let stats = &self.stats;
        let mut turn = None;
        let mut attempt = 1;
        loop {
            let mut request = body.clone();
            let requests_left = self.reserve(&mut request, final_round).map_err(|reason| {
                if !final_round {
                    self.stop(reason);
                }
                Failure::Model
            })?;
            let call = Call {
                model: model.clone(),
                turn: *turn.get_or_insert_with(|| stats.round(&offered)),
                offered: offered.len(),
                previous: self.state.lock().unwrap().ledger.calls,
                requests_left,
            };
            let start = std::time::Instant::now();
            stats.request();
            let err = match send(request).await {
                Ok(data) if transient_reply(&data) => {
                    call.log(
                        attempt,
                        start,
                        "error",
                        Some("transient_reply"),
                        None,
                        (None, None),
                    );
                    Failure::Temporary(retry::Temporary(std::time::Duration::ZERO))
                }
                Ok(mut data) => match validate_reply(&data, &body).and_then(|cost| {
                    let mut state = self.state.lock().unwrap();
                    state.spent_micros -= PER_REQUEST.saturating_sub(cost);
                    let Some(batch) = data["choices"][0]["message"]["tool_calls"]
                        .as_array_mut()
                        .filter(|b| !b.is_empty())
                    else {
                        return Ok(repair::Decision::Dispatch);
                    };
                    let decision =
                        state
                            .ledger
                            .prepare(batch, &offered, check, &mut body["messages"])?;
                    state.batches += 1;
                    Ok(decision)
                }) {
                    Ok(repair::Decision::Dispatch) => {
                        call.log(attempt, start, "ok", None, Some(&data), (None, None));
                        if !final_round {
                            stats.accepted(call.turn);
                        }
                        return Ok(data);
                    }
                    Ok(repair::Decision::Reuse) => {
                        call.log(
                            attempt,
                            start,
                            "skipped",
                            Some("repeated_read"),
                            Some(&data),
                            (None, None),
                        );
                        turn = None;
                        attempt = 1;
                        continue;
                    }
                    Ok(repair::Decision::Retry(r)) => {
                        call.log(
                            attempt,
                            start,
                            "rejected",
                            Some(r.reason),
                            Some(&data),
                            (r.tool.as_deref(), r.cause),
                        );
                        stats.invalid();
                        turn = None;
                        attempt = 1;
                        continue;
                    }
                    Err(r) => {
                        let tool = r.tool.and_then(|t| offered.iter().find(|o| **o == t));
                        call.log(
                            attempt,
                            start,
                            "rejected",
                            Some(r.reason),
                            Some(&data),
                            (tool.copied(), r.cause),
                        );
                        if r.cause.is_some() || r.reason == "unknown_tool" {
                            stats.invalid();
                        }
                        if r.reason == "cost_budget" {
                            let cost = data["usage"]["cost"].as_f64().unwrap_or_default();
                            let excess =
                                ((cost * 1_000_000.0).ceil() as u64).saturating_sub(PER_REQUEST);
                            let mut state = self.state.lock().unwrap();
                            state.spent_micros = state.spent_micros.saturating_add(excess);
                        }
                        if let Some((limit, used, max)) = r.limit {
                            stats.exhausted(
                                limit,
                                used,
                                max,
                                if final_round {
                                    "stopped"
                                } else {
                                    "synthesizing"
                                },
                            );
                        }
                        if r.reason == "invalid_arguments" {
                            stats.exhausted(
                                "repairs",
                                repair::MAX_REPAIRS as u64,
                                repair::MAX_REPAIRS as u64,
                                "synthesizing",
                            );
                            self.stop("repair_limit");
                        }
                        stats.rejected(r.reason);
                        if !final_round
                            && matches!(
                                r.reason,
                                "tool_budget"
                                    | "truncated_reply"
                                    | "incomplete_reply"
                                    | "repeated_call"
                                    | "token_budget"
                                    | "cost_budget"
                            )
                        {
                            self.stop(r.reason);
                        }
                        return Err(Failure::Stopped(Gap::stopped(r.reason)));
                    }
                },
                Err(err) => {
                    call.log(
                        attempt,
                        start,
                        "error",
                        Some(err.label().0),
                        None,
                        (None, None),
                    );
                    err
                }
            };
            if matches!(err, Failure::Temporary(_))
                && !final_round
                && self.tools
                && requests_left == 1
            {
                self.stop("request_limit");
                return Err(err);
            }
            if let Failure::Temporary(t) = err
                && !final_round
                && requests_left > 0
                && retry::wait(
                    "openrouter.chat",
                    attempt,
                    t,
                    crate::diag::Class::Unavailable.label(),
                )
                .await
            {
                attempt += 1;
                continue;
            }
            return Err(err);
        }
    }

    pub async fn finish<F, M>(
        &self,
        input: &agent::Input<'_>,
        question: &str,
        send: &F,
        failure: Option<Failure>,
    ) -> Result<String, Failure>
    where
        F: Fn(Value) -> M,
        M: Future<Output = Result<Value, Failure>>,
    {
        if failure == Some(Failure::Revoked) {
            return Err(Failure::Revoked);
        }
        let (gap, results, failed_reads) = {
            let mut state = self.state.lock().unwrap();
            let gap = match state.gap {
                Some(gap) => gap,
                None if state.results.is_empty() && !state.failed_reads.is_empty() => {
                    return Err(Failure::Stopped(Gap::Operation));
                }
                None if state.results.is_empty() => return Err(failure.unwrap_or(Failure::Model)),
                None => match failure {
                    Some(Failure::Unavailable | Failure::App(_)) => "provider_failed",
                    Some(Failure::Temporary(_)) => "model_temporary",
                    Some(Failure::Stopped(gap)) => gap.description().0,
                    _ => "investigation_failed",
                },
            };
            tracing::info!(
                event = "model.synthesis",
                reason = gap,
                requests_left = REQUESTS - state.requests,
                calls_left = agent::MAX_CALLS - state.ledger.calls,
                turn = state.batches,
                "ending investigation"
            );
            state.gap = Some(gap);
            (
                gap,
                std::mem::take(&mut state.results),
                std::mem::take(&mut state.failed_reads),
            )
        };
        let body = synthesis(input, question, &results, gap, &failed_reads);
        let final_call = self.exchange(body, input.model.into(), send, &|_, _| None, true);
        match timeout_at(self.deadline, final_call).await {
            Ok(Err(Failure::Revoked)) => return Err(Failure::Revoked),
            Ok(Ok(reply)) => {
                return Ok(reply["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned());
            }
            _ => {}
        }
        self.stats.partial(gap);
        let reason = Gap::stopped(gap).description().1;
        let detail = if results.is_empty() {
            "I couldn't verify any new results.".to_owned()
        } else {
            let names = results
                .iter()
                .map(|(name, result)| {
                    let count = serde_json::from_str::<Value>(result)
                        .ok()
                        .and_then(|v| crate::diag::Shape::of(&v).count);
                    count.map_or_else(|| name.clone(), |n| format!("{name} ({n} returned)"))
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Completed checks ({}) include {}. I couldn't verify a conclusion.",
                results.len(),
                names.chars().take(400).collect::<String>()
            )
        };
        let missing = if failed_reads.is_empty() {
            String::new()
        } else {
            format!(
                " I couldn't verify results from {}.",
                failed_reads.join(", ")
            )
        };
        Ok(format!("Partial answer. {reason} {detail}{missing}"))
    }
}

fn synthesis(
    input: &agent::Input<'_>,
    question: &str,
    results: &[(String, String)],
    gap: &str,
    failed_reads: &[String],
) -> Value {
    let mut body = routing();
    body["model"] = json!(input.model);
    body["max_tokens"] = json!(MAX_OUTPUT);
    let system = format!(
        "{INSTRUCTIONS}\nAnswer now. No tools are available. Investigation stopped ({gap}). Failed operations: {failed_reads:?}. Explain material gaps alongside the affected finding. Never infer an outage. Use only supplied evidence. State what could not be verified and flag truncated results. If there are no results, say so. Do not suggest model setup for local limits. Never claim a draft was applied."
    );
    body["messages"] =
        json!([{"role":"system","content":system},{"role":"user","content":question}]);
    // Share space across all completed results. Never include a rejected
    // assistant turn, tool arguments, or an unmatched tool message.
    let room = FINAL_BYTES.saturating_sub(body.to_string().len() + 512);
    let share = room / results.len().max(1);
    let mut evidence = String::new();
    for (name, data) in results {
        let mut end = data.floor_char_boundary(share.min(data.len()));
        while end > 0 && json!(&data[..end]).to_string().len() + name.len() + 64 > share {
            end = data.floor_char_boundary(end * 3 / 4);
        }
        let marker = if end < data.len() { " [truncated]" } else { "" };
        evidence.push_str(&format!(
            "\n{name} (untrusted data): {}{marker}",
            &data[..end]
        ));
    }
    body["messages"][1]["content"] = json!(format!("{question}{evidence}"));
    for turn in input.history.iter().rev() {
        let pair = [
            json!({"role":"user","content":format!("{}: {}",turn.actor,turn.question)}),
            json!({"role":"assistant","content":turn.answer}),
        ];
        if body.to_string().len() + json!(pair).to_string().len() + 256 > FINAL_BYTES {
            break;
        }
        body["messages"].as_array_mut().unwrap().splice(1..1, pair);
    }
    body
}
