use super::*;
use agent::Gap;
use std::{sync::Mutex, time::Duration};
use tokio::time::{Instant, timeout_at};

const LONGEST_RETRY_WAIT: Duration = Duration::from_secs(60);
const REWRITE: &str = " Your previous reply was rejected and not shown to anyone. No tool can run now. Write only the answer, in plain sentences, with no tool-call syntax.";

fn without_empty_optionals(tools: &Value, name: &str, raw: &str) -> Option<String> {
    let parameters = &tools
        .as_array()?
        .iter()
        .find(|tool| tool["function"]["name"] == name)?["function"]["parameters"];
    let mut value = serde_json::from_str::<Value>(raw).ok()?;
    let object = value.as_object_mut()?;
    let sent = object.len();
    object.retain(|key, value| {
        value != ""
            || parameters["properties"][key]["minLength"]
                .as_u64()
                .is_none_or(|min| min == 0)
            || parameters["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|r| r == key))
    });
    (object.len() < sent).then(|| value.to_string())
}

fn argument_problems(tools: &Value, name: &str, raw: &str) -> Option<(String, String)> {
    let tool = tools
        .as_array()?
        .iter()
        .find(|tool| tool["function"]["name"] == name)?;
    let validator = jsonschema::options()
        .with_pattern_options(
            jsonschema::PatternOptions::regex()
                .size_limit(256 * 1024)
                .dfa_size_limit(64 * 1024),
        )
        .build(tool["function"].get("parameters")?)
        .ok()?;
    let value = serde_json::from_str::<Value>(raw).ok()?;
    let rule = validator
        .iter_errors(&value)
        .next()?
        .kind()
        .keyword()
        .to_owned();
    let mut problems = validator
        .iter_errors(&value)
        .take(3)
        .map(|e| format!("arguments{}: {}", e.instance_path(), e.masked()))
        .collect::<Vec<_>>()
        .join("; ");
    problems.truncate(problems.floor_char_boundary(300));
    Some((problems, rule))
}

fn reported_tokens(usage: &Value) -> u64 {
    usage["prompt_tokens"]
        .as_u64()
        .unwrap_or_default()
        .saturating_add(usage["completion_tokens"].as_u64().unwrap_or_default())
        .max(usage["total_tokens"].as_u64().unwrap_or_default())
}

/// What one request may spend. `input` is its serialized size plus framing,
/// the most tokens it can hold. `micros` is its planned price.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Grant {
    pub left: usize,
    pub input: usize,
    pub output: u64,
    pub micros: u64,
    /// The term that bound `output`, logged as fixed metadata.
    pub binding: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LengthRetry {
    Planning(u64),
    Answer(u64),
}

impl LengthRetry {
    fn phase(self) -> &'static str {
        match self {
            Self::Planning(_) => "planning_retry",
            Self::Answer(_) => "answer_retry",
        }
    }

    fn previous(self) -> u64 {
        match self {
            Self::Planning(cap) | Self::Answer(cap) => cap,
        }
    }
}

const CODING: &str = include_str!("prompts/coding.md");

fn output_guidance(limits: Limits, cap: u64, retry: Option<LengthRetry>) -> String {
    let planning = PLAN_OUTPUT.min(limits.model_output);
    let answer = ANSWER_OUTPUT.min(limits.model_output);
    // A rough English estimate, not a promise for code or other languages.
    let words = |n: u64| n.saturating_mul(3) / 4;
    let mut notice = format!(
        "Run output ceilings: planning {planning} tokens (~{} words); final answer {answer} tokens (~{} words). This response: at most {cap} tokens (~{} words), including any reasoning. Use an offered progress tool for public updates.",
        words(planning),
        words(answer),
        words(cap)
    );
    if matches!(retry, Some(LengthRetry::Planning(_))) {
        notice.push_str(
            " The previous response was cut off and discarded. Continue from the completed tool results. Use structured tool calls for remaining work. Split long file writes into smaller steps. Do not repeat completed actions or print tool calls in the answer.",
        );
    }
    if matches!(retry, Some(LengthRetry::Answer(_))) {
        notice.push_str(
            " The previous answer was cut off and discarded. Write a new, complete answer within this cap. Use the supplied conversation and tool results; do not call tools or repeat actions.",
        );
    }
    notice
}

pub(crate) fn append_system(prompt: &mut Value, report: &str) -> Result<(), &'static str> {
    match prompt {
        Value::Array(parts) => parts.push(json!({"type":"text","text":report})),
        Value::String(text) => {
            text.push('\n');
            text.push_str(report);
        }
        _ => return Err("invalid_prompt"),
    }
    Ok(())
}

impl Limits {
    /// The largest serialized request that the byte ceiling and the model
    /// window allow.
    pub(super) fn cap(self) -> usize {
        let window = self.context.saturating_sub(MAX_OUTPUT as usize + FRAMING);
        self.bytes.min(window.saturating_mul(BYTES_PER_TOKEN))
    }
    fn rates(self) -> [u64; 2] {
        self.price_nanos
            .unwrap_or([PROMPT_USD_PER_MILLION * 1000, OUTPUT_USD_PER_MILLION * 1000])
    }

    /// The planned price of a request, in micro-USD.
    fn price(self, bytes: usize, output: u64) -> u64 {
        let [prompt, rate] = self.rates();
        (tokens(bytes) as u64)
            .saturating_mul(prompt)
            .saturating_add(output.saturating_mul(rate))
            .div_ceil(1000)
    }

    /// The most a request can honestly cost: one token for every byte.
    fn bound(self, bytes: usize, output: u64) -> u64 {
        self.price(bytes.saturating_mul(BYTES_PER_TOKEN), output)
    }

    /// The largest request that `micros` pay for with a minimal answer.
    fn affordable(self, micros: u64) -> usize {
        let [prompt, output] = self.rates();
        let floor = MAX_OUTPUT.min(self.model_output);
        let input = micros
            .saturating_mul(1000)
            .saturating_sub(floor.saturating_mul(output));
        let tokens = input.checked_div(prompt).unwrap_or(u64::MAX);
        usize::try_from(tokens)
            .unwrap_or(usize::MAX)
            .saturating_mul(BYTES_PER_TOKEN)
            .min(self.cap())
    }

    /// Money kept back for the closing answer: a tenth of the budget, and
    /// enough for a short conversation.
    fn held(self) -> u64 {
        let least = self.price(HELD_BYTES, MAX_OUTPUT.min(self.model_output));
        least.max(self.micros / 10).min(self.micros / 2)
    }

    /// Choose the output for a request of `input` serialized bytes.
    pub(crate) fn output(
        self,
        input: usize,
        micros: u64,
        target: (&'static str, u64),
    ) -> Result<(u64, &'static str), &'static str> {
        let context = self
            .context
            .checked_sub(tokens(input))
            .map_or(0, |n| n as u64);
        let [_, rate] = self.rates();
        let cost = micros
            .saturating_sub(self.price(input, 0))
            .saturating_mul(1000)
            .checked_div(rate)
            .unwrap_or(u64::MAX);
        let terms = [
            target,
            ("model_output", self.model_output),
            ("context", context),
            ("cost", cost),
        ];
        let (binding, output) = terms.into_iter().min_by_key(|t| t.1).unwrap();
        // Never round up past a binding constraint to reach the floor.
        if output < MAX_OUTPUT.min(self.model_output) {
            return Err(match binding {
                "cost" => "cost_limit",
                _ => "context_limit",
            });
        }
        Ok((output, binding))
    }
    pub(super) fn usage(self, data: &Value, request: &Value) -> Result<usize, Rejection> {
        let output = request["max_tokens"].as_u64().unwrap_or(MAX_OUTPUT);
        let input = request.to_string().len().saturating_add(FRAMING);
        self.check_usage(data, input, output)
    }
    /// The reported tokens. A count above one token per byte, or above the
    /// model window, is not honest. One above the estimate is charged as is.
    fn check_usage(self, data: &Value, bytes: usize, output: u64) -> Result<usize, Rejection> {
        let debit = bytes.saturating_add(output as usize).min(self.context);
        let input = data["usage"]["prompt_tokens"]
            .as_u64()
            .ok_or_else(|| refuse("missing_usage"))?;
        let total = reported_tokens(&data["usage"]);
        if total > debit as u64 {
            return Err(limit("token_budget", "total_tokens", total, debit as u64));
        }
        if input.saturating_add(output) > debit as u64 {
            return Err(limit(
                "token_budget",
                "input_tokens",
                input,
                (debit as u64).saturating_sub(output),
            ));
        }
        Ok(total as usize)
    }
}
/// Time kept back for the closing answer: a tenth of the run, within these.
const FINAL_TIME: [Duration; 2] = [Duration::from_secs(13), Duration::from_secs(60)];
/// The conversation that the held-back money always pays for.
const HELD_BYTES: usize = 32 * 1024;
/// The most a small helper request may cost, such as a Smart decision.
pub(super) const PER_REQUEST: u64 = 720_000;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct State {
    ledger: repair::Ledger,
    #[serde(default)]
    sandboxed: bool,
    requests: usize,
    batches: usize,
    spent_micros: u64,
    results: Vec<(String, String)>,
    failed_reads: Vec<String>,
    #[serde(skip)]
    empty: bool,
    #[serde(skip)]
    gap: Option<&'static str>,
    /// What the closing turn is told. Set once: a run closes one time.
    #[serde(skip)]
    closing: Option<String>,
    #[serde(skip)]
    last: Option<Last>,
}

/// The newest request of the run, so that a run that ends outside Rig still
/// answers from the same conversation.
struct Last {
    body: Value,
    memory: Option<Arc<crate::recall::Attached>>,
    /// Results already in `body`. Later ones are added for the closing turn.
    results: usize,
}

pub(crate) struct Budget {
    pub(crate) coding: Option<std::sync::Arc<str>>,
    limits: Limits,
    state: Mutex<State>,
    deadline: Instant,
    closing_time: Duration,
    pub(super) tools: bool,
    stats: Arc<agent::Stats>,
    pub(crate) native_offer: Option<Arc<agent::plugin::Offer>>,
    pub(crate) recall: Option<Arc<(crate::App, crate::Job)>>,
    /// The run's mark for content the requester did not type.
    pub(crate) behavior_guidance: Option<String>,
    /// The request carries evidence from a tool the host already ran.
    pub(crate) supplied: bool,
}

impl Budget {
    pub fn new(limits: Limits, deadline: Instant, tools: bool, stats: Arc<agent::Stats>) -> Self {
        Self {
            coding: None,
            limits,
            state: Mutex::default(),
            recall: None,
            behavior_guidance: None,
            supplied: false,
            native_offer: None,
            closing_time: (deadline.saturating_duration_since(Instant::now()) / 10)
                .clamp(FINAL_TIME[0], FINAL_TIME[1]),
            deadline,
            tools,
            stats,
        }
    }

    pub(crate) fn targets(&self) -> crate::recall::Targets {
        crate::recall::Targets::for_model(self.limits.context, MAX_OUTPUT as usize + 256)
    }

    /// Bytes earlier turns may take in a request, tool results included.
    pub(crate) fn window(&self) -> (usize, usize) {
        let tokens = self.targets().history;
        let cap = self.limits.affordable(self.limits.micros) / 2;
        (tokens, crate::recall::Targets::bytes(tokens).min(cap))
    }

    pub(crate) fn snapshot(&self) -> Option<Value> {
        serde_json::to_value(&*self.state.lock().ok()?).ok()
    }
    pub(crate) fn restore(&mut self, state: Value) -> Option<()> {
        self.state = Mutex::new(serde_json::from_value(state).ok()?);
        Some(())
    }
    pub fn cutoff(&self) -> Instant {
        if self.tools {
            self.deadline - self.closing_time
        } else {
            self.deadline
        }
    }

    fn attempt_deadline(&self, final_round: bool) -> (Instant, Gap) {
        self.attempt_deadline_with(final_round, self.limits.chat_timeout)
    }

    fn attempt_deadline_with(&self, final_round: bool, timeout: Duration) -> (Instant, Gap) {
        let end = if final_round {
            self.deadline
        } else {
            self.cutoff()
        };
        let provider = Instant::now() + timeout;
        if provider < end {
            (provider, Gap::ProviderTimeout)
        } else {
            (end, Gap::Deadline)
        }
    }

    fn attempt_timeout(&self, retry: Option<LengthRetry>, output: u64) -> Duration {
        let normal = self.limits.chat_timeout;
        if matches!(retry, Some(LengthRetry::Answer(previous)) if output > previous) {
            normal
                .saturating_mul(2)
                .min(Duration::from_secs(300))
                .max(normal)
        } else {
            normal
        }
    }

    /// The host's answer to a call of a refused batch, which must not run.
    pub(crate) fn refusal(&self, id: &str) -> Option<String> {
        self.state.lock().unwrap().ledger.refusal(id)
    }

    pub fn record(&self, name: &str, result: String) {
        let mut state = self.state.lock().unwrap();
        let Ok(data) = serde_json::from_str::<Value>(&result) else {
            // Plain-text notices (including drafts) are not observations.
            return;
        };
        if matches!(name, "sandbox_start" | "sandbox_resume") && data["error"].is_null() {
            state.sandboxed = true;
        }
        if name == "wait"
            && data["waited_seconds"]
                .as_u64()
                .is_some_and(|seconds| seconds > 0)
        {
            state.ledger.after_wait();
        }
        if data["operation_failed"] == true {
            state.failed_reads.push(name.to_owned());
            return;
        }
        if data.get("clarification").is_some() {
            return;
        }
        state.empty |= crate::diag::Shape::of(&data).outcome() == "empty";
        state.results.push((name.into(), result));
    }

    /// Host-recorded activity a final answer must not deny.
    pub(crate) fn ran(&self) -> bool {
        self.state.lock().unwrap().ledger.dispatched() > 0 || self.supplied
    }

    /// Replace a final-answer denial of recorded tool use.
    pub(crate) fn ground(&self, text: String) -> String {
        match super::claims::correct(&text, self.ran()) {
            Some(fixed) => {
                tracing::info!(
                    event = "model.tool_claim",
                    outcome = "corrected",
                    "replaced a denial of recorded tool use"
                );
                fixed
            }
            None => text,
        }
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

    /// End tool use: the next request is the run's last and only answers.
    fn close(&self, reason: &'static str) {
        let ran = self.ran();
        let mut state = self.state.lock().unwrap();
        tracing::info!(
            event = "model.synthesis",
            reason,
            requests_left = self.limits.attempts - state.requests,
            calls_left = self.limits.calls - state.ledger.calls,
            turn = state.batches,
            "ending investigation"
        );
        state.gap = Some(reason);
        state.closing = Some(closing(reason, &state.failed_reads, ran));
    }

    /// The closing turn was requested, so the run may use its whole deadline.
    pub(crate) fn closed(&self) -> bool {
        self.state.lock().unwrap().closing.is_some()
    }

    /// Rig's answer, with the host's reason when a limit ended the run.
    pub(crate) fn finished(&self, text: String) -> String {
        let gap = {
            let state = self.state.lock().unwrap();
            state.closing.as_ref().and(state.gap)
        };
        gap.map_or(text.clone(), |gap| self.labelled(gap, text))
    }

    fn labelled(&self, gap: &'static str, text: String) -> String {
        self.stats.partial(gap);
        format!("Partial answer. {}\n{text}", stop_reason(gap))
    }

    // Debit a full generation before dispatch, including retries. Only a
    // validated usage report can release the unused portion.
    fn reserve(
        &self,
        body: &mut Value,
        final_round: bool,
        length_retry: Option<LengthRetry>,
        image: bool,
    ) -> Result<Grant, &'static str> {
        let framing = FRAMING
            + if image {
                vision::TOKENS * BYTES_PER_TOKEN
            } else {
                0
            };
        let mut state = self.state.lock().unwrap();
        let left = self.limits.attempts - state.requests;
        let calls = self.limits.calls - state.ledger.calls;
        let micros = self.limits.micros.saturating_sub(state.spent_micros);
        let answer_retry = matches!(length_retry, Some(LengthRetry::Answer(_)));
        // Keep a synthesis request behind speculative work. If only one
        // request remains after a clipped answer, prefer a bounded regeneration
        // with the original evidence; any fallback after it must be local.
        let reserve = usize::from(self.tools && !final_round && (!answer_retry || left > 1));
        let time = self.deadline.saturating_duration_since(Instant::now());
        if self
            .attempt_deadline(final_round || (answer_retry && reserve == 0))
            .0
            <= Instant::now()
        {
            return Err("deadline");
        }
        if reserve > 0 && !answer_retry && calls == 0 {
            self.stats.exhausted(
                "tool_calls",
                state.ledger.calls as u64,
                self.limits.calls as u64,
                "synthesizing",
            );
            return Err("call_limit");
        }
        if left <= reserve {
            self.stats.exhausted(
                "model_requests",
                state.requests as u64,
                self.limits.attempts as u64,
                "synthesizing",
            );
            return Err("request_limit");
        }
        // Hold back the closing answer before another planning turn.
        let held = if reserve > 0 { self.limits.held() } else { 0 };
        let available = micros.saturating_sub(held);
        let answer = final_round || !self.tools || answer_retry;
        let target = match (answer, time >= FINAL_TIME[0]) {
            (true, true) => ("answer", ANSWER_OUTPUT),
            (true, false) => ("time", MAX_OUTPUT),
            (false, _) if length_retry.is_some() => ("retry", ANSWER_OUTPUT),
            (false, _) => ("planning", PLAN_OUTPUT),
        };
        // Reserve the serialized overhead of the largest possible note for this
        // request before compaction. The actual cap is filled in after pricing.
        let max_output = target.1.min(self.limits.model_output);
        body["max_tokens"] = json!(max_output);
        // A long run ends before its evidence is cut to save money. Only the
        // first request and the closing answer shrink to what is left.
        let affordable = self.limits.affordable(available);
        let cap = if final_round || state.requests == 0 {
            affordable
        } else {
            self.limits.cap()
        };
        let closing = state.closing.clone().filter(|_| final_round);
        let guidance = |output| {
            let ceilings = output_guidance(self.limits, output, length_retry);
            match &closing {
                Some(note) => format!("{note}\n{ceilings}"),
                None => ceilings,
            }
        };
        let prompt = &body["messages"][0]["content"];
        let mut padded = prompt.clone();
        append_system(&mut padded, &guidance(max_output))?;
        let note = padded.to_string().len() - prompt.to_string().len();
        let wire_target = cap.saturating_sub(framing + note);
        if !answer_retry {
            crate::worker::shed(body, wire_target);
            crate::recall::fit(body, wire_target);
            compact::request(body, wire_target);
            if final_round && body.to_string().len() > wire_target {
                drop_earlier(body);
            }
            if body.to_string().len() > wire_target {
                trim_system(body, wire_target);
            }
        }
        // A regeneration uses the whole original conversation and every tool
        // result, not compacted fragments. If it doesn't fit, the closing turn
        // follows rather than a weakened retry.
        if body.to_string().len() > wire_target {
            return Err("context_limit");
        }
        let limited = self.limits.micros < u64::MAX
            || self.limits.duration < crate::limits::LONGEST
            || self.limits.calls < crate::limits::UNBOUNDED;
        if reserve > 0 && !answer_retry && limited {
            let report = format!(
                "Remaining budget: ${:.2}, {} s, {calls} tool calls. Repeat a status read only after a successful wait.",
                available as f64 / 1_000_000.0,
                time.saturating_sub(self.closing_time).as_secs(),
            );
            append_system(&mut body["messages"][0]["content"], &report)?;
            compact::request(body, wire_target);
            if body.to_string().len() > wire_target {
                trim_system(body, wire_target);
                if body.to_string().len() > wire_target {
                    return Err("context_limit");
                }
            }
        }
        let estimated = body.to_string().len().saturating_add(framing + note);
        if estimated > affordable {
            return Err("cost_limit");
        }
        let (output, binding) = self.limits.output(estimated, available, target)?;
        body["max_tokens"] = json!(output);
        append_system(&mut body["messages"][0]["content"], &guidance(output))?;
        let input = body.to_string().len().saturating_add(framing);
        debug_assert!(input <= estimated);
        let price = self.limits.price(input, output);
        // `bytes` is the serialized estimate with framing, never a token count.
        tracing::info!(
            event = "model.output",
            limit = binding,
            bytes = input,
            output,
            "request envelope"
        );
        body["max_tokens"] = json!(output);
        state.requests += 1;
        state.spent_micros = state.spent_micros.saturating_add(price);
        Ok(Grant {
            left: left - 1,
            input,
            output,
            micros: price,
            binding,
        })
    }

    /// A council member uses the parent generation ledger and has no path through
    /// history attachment, Rig tool dispatch, repairs, retries, or fallback.
    pub(crate) async fn council_exchange<F, M>(
        &self,
        mut body: Value,
        window: (Option<usize>, Option<u64>),
        send: &F,
    ) -> Result<String, Failure>
    where
        F: Fn(Value) -> M,
        M: Future<Output = Result<Value, Failure>>,
    {
        const OUTPUT: u64 = 4_000;
        const INPUT_BYTES: usize = 40 * 1024;
        let model = body["model"]
            .as_str()
            .filter(|m| valid_model(m))
            .ok_or(Failure::Model)?
            .to_owned();
        let output = OUTPUT.min(window.1.unwrap_or(OUTPUT));
        body["max_tokens"] = json!(output);
        let size = body.to_string().len();
        let input = size.saturating_add(FRAMING);
        let context = window
            .0
            .unwrap_or(self.limits.context)
            .min(self.limits.context);
        let debit = tokens(input).saturating_add(output as usize);
        // The council may use another model, so its price is the route's ceiling.
        let price = Limits {
            price_nanos: None,
            ..self.limits
        }
        .price(input, output);
        let (end, cause) = self.attempt_deadline(false);
        if size > self.limits.bytes.min(INPUT_BYTES)
            || output < 200
            || debit > context
            || end <= Instant::now()
            || !body["tools"].is_null()
            || !body["tool_choice"].is_null()
            || !body["models"].is_null()
        {
            return Err(Failure::Model);
        }
        {
            let mut state = self.state.lock().unwrap();
            if state.requests.saturating_add(2) > self.limits.attempts
                || state
                    .spent_micros
                    .saturating_add(price)
                    .saturating_add(self.limits.held())
                    > self.limits.micros
            {
                return Err(Failure::Model);
            }
            state.requests += 1;
            state.spent_micros += price;
        }
        self.stats.request();
        let reply = timeout_at(end, send(body.clone()))
            .await
            .unwrap_or(Err(Failure::Stopped(cause)))?;
        let usage = &reply["usage"];
        let cost = (usage["cost"].as_f64().unwrap_or_default() * 1_000_000.0).ceil() as u64;
        let mut state = self.state.lock().unwrap();
        // Malformed replies may still carry real usage. Keep their entire
        // up-front reservation and account for any provider overage.
        state.spent_micros = state
            .spent_micros
            .saturating_add(cost.saturating_sub(price));
        let actual = validate_reply(&reply, &body).map_err(|_| Failure::Model)?;
        self.limits
            .check_usage(&reply, input, output)
            .map_err(|_| Failure::Model)?;
        let msg = &reply["choices"][0]["message"];
        if reply["model"] != model
            || !msg["tool_calls"].is_null()
            || !msg["function_call"].is_null()
        {
            return Err(Failure::Model);
        }
        let text = msg["content"]
            .as_str()
            .filter(|s| s.len() <= 16_000)
            .ok_or(Failure::Model)?;
        state.spent_micros = state
            .spent_micros
            .saturating_sub(price.saturating_sub(actual));
        Ok(text.to_owned())
    }

    pub(super) async fn exchange<F, M>(
        &self,
        mut body: Value,
        model: Arc<str>,
        send: &F,
        check: &(dyn Fn(&str, &str) -> Option<agent::Effect> + Sync),
        mut final_round: bool,
    ) -> Result<Value, Failure>
    where
        F: Fn(Value) -> M,
        M: Future<Output = Result<Value, Failure>>,
    {
        let sandboxed = self.state.lock().unwrap().sandboxed;
        if sandboxed {
            append_system(&mut body["messages"][0]["content"], CODING)
                .map_err(|_| Failure::Model)?;
        }
        let coding = self.coding.clone().filter(|_| sandboxed);
        let model = match coding {
            Some(coding) => {
                body["model"] = json!(&*coding);
                coding
            }
            None => model,
        };
        let targets = self.targets();
        let cap = self
            .limits
            .affordable(self.limits.micros)
            .saturating_sub(FRAMING);
        if let Some(rates) = self.limits.price_nanos {
            // Bind the cached quote to exactly the model the budget resolved.
            // Do not discount a provider/model fallback.
            if body["model"].as_str() != Some(model.as_ref()) || !body["models"].is_null() {
                return Err(Failure::Model);
            }
            route_prices(&mut body, rates);
        }
        let mut picture = vision::Picture::take(
            &mut body,
            self.limits.vision && self.limits.price_nanos.is_some(),
        );
        separate(&mut body);
        // A closing request already carries the run's memory and history.
        let attached_memory = if final_round {
            let mut state = self.state.lock().unwrap();
            state.last.take().and_then(|last| last.memory)
        } else if let Some(scope) = &self.recall {
            // Channel memory comes before optional thread context.
            let memory = crate::recall::Targets::bytes(targets.memory);
            crate::worker::shed(&mut body, cap.saturating_sub(memory));
            crate::recall::attach(&scope.0, &scope.1, &mut body, cap, memory)
                .await
                .map(Arc::new)
        } else {
            None
        };
        if !final_round {
            let mut state = self.state.lock().unwrap();
            let results = state.results.len();
            state.last = Some(Last {
                body: body.clone(),
                memory: attached_memory.clone(),
                results,
            });
        }
        // Registered tool names from Rig's request, never model text.
        let tools = body["tools"].clone();
        let mut offered: Vec<&str> = tools
            .as_array()
            .filter(|_| !final_round)
            .into_iter()
            .flatten()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        // Rig refuses a forced choice outside its final active tools. Never
        // send one, widen the selection or retry with every tool.
        if !final_round
            && body["tool_choice"]["function"]["name"]
                .as_str()
                .is_some_and(|name| !offered.contains(&name))
        {
            self.stats.rejected("tool_choice_not_offered");
            return Err(Failure::Model);
        }

        let stats = &self.stats;
        let mut turn = stats.round(&offered);
        let mut attempt = 1;
        let mut retrying_timeout = false;
        let mut length_retry: Option<LengthRetry> = None;
        let mut rewritten = false;
        let mut waits = 0;
        let mut busy_since = None;
        loop {
            let mut request = body.clone();
            let answer_retry = matches!(length_retry, Some(LengthRetry::Answer(_)));
            if answer_retry || final_round {
                forbid_tools(&mut request, self.limits.tool_choice);
            }
            let phase = length_retry
                .map(LengthRetry::phase)
                .unwrap_or(if final_round {
                    "synthesis"
                } else if self.tools {
                    "planning"
                } else {
                    "answer"
                });
            let reserved = self.reserve(&mut request, final_round, length_retry, picture.is_some());
            if reserved.is_err() && picture.take().is_some() {
                continue;
            }
            // A local limit ends tool use, not the conversation: Rig's last
            // turn answers from everything it already holds.
            if let Err(reason @ ("call_limit" | "request_limit" | "cost_limit" | "context_limit")) =
                reserved
                && self.tools
                && !final_round
                && length_retry.is_none()
                && !retrying_timeout
            {
                self.close(reason);
                final_round = true;
                offered.clear();
                attempt = 1;
                turn = stats.round(&offered);
                continue;
            }
            let grant = reserved.map_err(|reason| {
                if let Some(retry) = length_retry {
                    tracing::warn!(
                        event = "model.output_retry",
                        phase,
                        outcome = "skipped",
                        reason,
                        previous_output_cap = retry.previous(),
                        "length retry could not reserve a request"
                    );
                }
                if retrying_timeout && reason != "deadline" {
                    return Failure::Stopped(Gap::ProviderTimeout);
                }
                if !final_round {
                    self.stop(if reason == "no_larger_output_cap" {
                        "truncated_reply"
                    } else {
                        reason
                    });
                }
                Failure::Model
            })?;
            let call = Call {
                model: model.clone(),
                turn,
                offered: if answer_retry { 0 } else { offered.len() },
                phase,
                output_cap: grant.output,
                max_calls: self.limits.calls,
                previous: self.state.lock().unwrap().ledger.calls,
                requests_left: grant.left,
            };
            let start = std::time::Instant::now();
            stats.request();
            let attempt_timeout = self.attempt_timeout(length_retry, grant.output);
            let (end, cause) = self.attempt_deadline_with(
                final_round || (answer_retry && grant.left == 0),
                attempt_timeout,
            );
            if end <= Instant::now() {
                return Err(Failure::Stopped(Gap::Deadline));
            }
            if let (Some(attached), Some(scope)) = (&attached_memory, &self.recall) {
                attached.pin(&scope.1, &request);
            }
            use crate::worker::ProgressPhase;
            crate::worker::progress(if final_round || !self.tools || answer_retry {
                ProgressPhase::Writing
            } else {
                ProgressPhase::Reviewing
            });
            let mut outgoing = request.clone();
            let inspecting = picture.is_some();
            if let Some(image) = picture.take() {
                image.attach(&mut outgoing);
            }
            let reply = timeout_at(
                end,
                CHAT_ATTEMPT_TIMEOUT.scope(attempt_timeout, send(outgoing)),
            )
            .await
            .unwrap_or(Err(Failure::Stopped(cause)));
            retrying_timeout = false;
            // Even an error or malformed reply can report a larger bill.
            if let Ok(data) = &reply {
                let usage = &data["usage"];
                let cost = (usage["cost"].as_f64().unwrap_or_default() * 1_000_000.0).ceil() as u64;
                let mut state = self.state.lock().unwrap();
                state.spent_micros = state
                    .spent_micros
                    .saturating_add(cost.saturating_sub(grant.micros));
            }
            // A provider can accept image input but reject images in tool results.
            // Retry as text with a fresh reservation and authorization, never replay pixels.
            if inspecting
                && (matches!(reply, Err(Failure::Model))
                    || reply.as_ref().is_ok_and(|r| !r["error"].is_null()))
            {
                attempt += 1;
                continue;
            }
            let err = match reply {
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
                Ok(mut data) => match validate_priced(
                    &data,
                    &request,
                    self.limits.bound(grant.input, grant.output),
                    grant.input,
                    self.limits.rates(),
                )
                .and_then(|cost| {
                    let mut state = self.state.lock().unwrap();
                    self.limits.check_usage(&data, grant.input, grant.output)?;
                    state.spent_micros = state
                        .spent_micros
                        .saturating_sub(grant.micros.saturating_sub(cost));
                    let Some(batch) = data["choices"][0]["message"]["tool_calls"]
                        .as_array_mut()
                        .filter(|b| !b.is_empty())
                    else {
                        return Ok(repair::Decision::Dispatch);
                    };
                    if final_round || answer_retry {
                        return Err(refuse("tools_not_offered"));
                    }
                    for call in &mut *batch {
                        let Some(name) = call["function"]["name"].as_str() else {
                            continue;
                        };
                        if offered.contains(&name) {
                            continue;
                        }
                        let alias = agent::tool_alias(name)
                            .filter(|alias| offered.contains(alias))
                            .map(str::to_owned)
                            .or_else(|| {
                                self.native_offer.as_ref()?.native_tool_name(name, &offered)
                            });
                        if let Some(alias) = alias {
                            call["function"]["name"] = json!(alias);
                        }
                    }
                    for call in &mut *batch {
                        let function = &call["function"];
                        if let Some(raw) = function["name"]
                            .as_str()
                            .zip(function["arguments"].as_str())
                            .and_then(|(name, raw)| without_empty_optionals(&tools, name, raw))
                        {
                            call["function"]["arguments"] = json!(raw);
                        }
                    }
                    let sent: Vec<[String; 3]> = batch
                        .iter()
                        .map(|call| {
                            [
                                &call["id"],
                                &call["function"]["name"],
                                &call["function"]["arguments"],
                            ]
                            .map(|v| v.as_str().unwrap_or_default().to_owned())
                        })
                        .collect();
                    let decision = state.ledger.prepare(batch, &offered, check, self.limits)?;
                    if let repair::Decision::Refuse(Some(_)) = &decision {
                        for [id, name, raw] in &sent {
                            if let Some((problems, rule)) = argument_problems(&tools, name, raw) {
                                tracing::warn!(
                                    event = "tool.arguments",
                                    tool = name.as_str(),
                                    rule,
                                    "told the model what was wrong"
                                );
                                state.ledger.explain(id, &problems);
                            }
                        }
                    }
                    state.batches += 1;
                    if let repair::Decision::Refuse(rejection) = &decision {
                        for call in batch.iter() {
                            if let Some(name) = call["function"]["name"].as_str() {
                                let reason = match rejection {
                                    Some(r) if r.tool.as_deref() == Some(name) => {
                                        r.cause.unwrap_or(r.reason)
                                    }
                                    Some(_) => "batch_skipped",
                                    None => "already_read",
                                };
                                stats.record_tool(name, "skipped", Some(reason));
                            }
                        }
                        // Assistant prose, reasoning and provider metadata can
                        // repeat the refused arguments. Rig gets the calls only.
                        let calls = data["choices"][0]["message"]["tool_calls"].take();
                        data["choices"][0]["message"] =
                            json!({"role":"assistant","content":null,"tool_calls":calls});
                    }
                    Ok(decision)
                }) {
                    Ok(repair::Decision::Dispatch) => {
                        call.log(attempt, start, "ok", None, Some(&data), (None, None));
                        if !final_round {
                            stats.accepted(call.turn);
                        }
                        return Ok(data);
                    }
                    // Rig answers each call with the host's reason instead of
                    // running it, and asks the model again.
                    Ok(repair::Decision::Refuse(None)) => {
                        let reason = Some("repeated_read");
                        call.log(attempt, start, "skipped", reason, Some(&data), (None, None));
                        return Ok(data);
                    }
                    Ok(repair::Decision::Refuse(Some(r))) => {
                        let tool = (r.tool.as_deref(), r.cause);
                        call.log(
                            attempt,
                            start,
                            "rejected",
                            Some(r.reason),
                            Some(&data),
                            tool,
                        );
                        if r.reason != "policy_denied" {
                            stats.invalid();
                        }
                        return Ok(data);
                    }
                    Err(r) => {
                        let tool = r
                            .tool
                            .as_deref()
                            .and_then(|t| offered.iter().find(|o| **o == t));
                        call.log(
                            attempt,
                            start,
                            "rejected",
                            Some(r.reason),
                            Some(&data),
                            (tool.copied(), r.cause),
                        );
                        if r.cause.is_some() || r.reason == "unknown_tool" {
                            stats.record_tool(
                                tool.copied().unwrap_or("unknown"),
                                "rejected",
                                Some(r.cause.unwrap_or(r.reason)),
                            );
                            stats.invalid();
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
                        if r.reason == "truncated_reply" {
                            let calls = &data["choices"][0]["message"]["tool_calls"];
                            let state = self.state.lock().unwrap();
                            let continue_work = state.ledger.calls > 0
                                && !offered.is_empty()
                                && length_retry.is_none()
                                && grant.left > 1;
                            let text_answer = !continue_work
                                && (calls.is_null() || calls.as_array().is_some_and(Vec::is_empty));
                            let kind = if text_answer {
                                LengthRetry::Answer(grant.output)
                            } else {
                                LengthRetry::Planning(grant.output)
                            };
                            let guard = if final_round {
                                Some("synthesis")
                            } else if length_retry.is_some() {
                                Some("already_retried")
                            } else if !text_answer && !self.tools {
                                Some("tools_disabled")
                            } else if grant.left <= usize::from(self.tools && !text_answer) {
                                Some("request_reserve")
                            } else {
                                None
                            };
                            if let Some(reason) = guard {
                                tracing::info!(
                                    event = "model.output_retry",
                                    phase = kind.phase(),
                                    outcome = "skipped",
                                    reason,
                                    previous_output_cap = grant.output,
                                    "length retry was not eligible"
                                );
                            } else {
                                // The rejected reply itself is never fed back. A
                                // regenerated answer cannot advance the tool ledger.
                                length_retry = Some(kind);
                                attempt += 1;
                                continue;
                            }
                        }
                        let reached_for_tools =
                            matches!(r.reason, "invalid_text" | "tools_not_offered");
                        if final_round && !rewritten && reached_for_tools {
                            stats.rejected(r.reason);
                            {
                                let mut state = self.state.lock().unwrap();
                                state.requests -= 1;
                                if let Some(note) = &mut state.closing {
                                    note.push_str(REWRITE);
                                }
                            }
                            rewritten = true;
                            attempt += 1;
                            continue;
                        }
                        let terminal = if answer_retry && r.reason == "tools_not_offered" {
                            // A regeneration without tools still asked for one:
                            // the work was too large to finish, not a wrong app.
                            let stop = "answer_unfinished";
                            if !final_round {
                                self.stop(stop);
                            }
                            stop
                        } else if r.reason == "invalid_arguments" {
                            stats.exhausted(
                                "repairs",
                                repair::MAX_REPAIRS as u64,
                                repair::MAX_REPAIRS as u64,
                                "synthesizing",
                            );
                            let stop = "repair_limit";
                            self.stop(stop);
                            stop
                        } else {
                            r.reason
                        };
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
                        return Err(Failure::Stopped(Gap::stopped(terminal)));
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
            let (delay, reason) = match err {
                Failure::Temporary(t) => {
                    let since = *busy_since.get_or_insert_with(Instant::now);
                    waits += 1;
                    let Some(pause) = retry::busy_pause(waits, since.elapsed(), t.0) else {
                        tracing::warn!(
                            event = "provider.retry",
                            provider = "openrouter",
                            decision = "give_up",
                            limit = "patience",
                            "the provider stayed busy"
                        );
                        return Err(err);
                    };
                    (
                        retry::Temporary(pause),
                        crate::diag::Class::Unavailable.label(),
                    )
                }
                Failure::Stopped(Gap::ProviderTimeout) => {
                    retrying_timeout = true;
                    (retry::Temporary(Duration::ZERO), "provider_timeout")
                }
                _ => return Err(err),
            };
            let busy_close = final_round && !retrying_timeout && grant.left > 0;
            if !busy_close && (final_round || answer_retry || grant.left <= usize::from(self.tools))
            {
                if !final_round && self.tools && !retrying_timeout {
                    self.stop("request_limit");
                }
                return Err(err);
            }
            let until = if final_round {
                self.deadline
            } else {
                self.cutoff()
            };
            let longest = until
                .saturating_duration_since(Instant::now())
                .clamp(Duration::from_secs(5), LONGEST_RETRY_WAIT);
            let tries = if retrying_timeout {
                attempt
            } else {
                waits.min(2)
            };
            let wait = retry::wait_within("openrouter.chat", tries, delay, reason, longest);
            let (end, cause) = self.attempt_deadline(final_round);
            match timeout_at(end, wait).await {
                Ok(true) => attempt += 1,
                Ok(false) => return Err(err),
                Err(_) => return Err(Failure::Stopped(cause)),
            }
        }
    }

    /// Answer a run that Rig could not finish: a failed or cut-off tool, a
    /// refused reply, or no time for another turn. One closing turn over the
    /// same conversation, then a text from the host alone.
    pub async fn finish<F, M>(
        &self,
        model: &str,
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
        let closed = self.closed();
        let (mut gap, last) = {
            let mut state = self.state.lock().unwrap();
            let gap = match state.gap {
                Some(gap) => gap,
                None if failure == Some(Failure::Stopped(Gap::Deadline)) => "deadline",
                None if state.results.is_empty()
                    && failure == Some(Failure::Stopped(Gap::ProviderTimeout)) =>
                {
                    return Err(Failure::Stopped(Gap::ProviderTimeout));
                }
                None if state.results.is_empty() && !state.failed_reads.is_empty() => {
                    return Err(Failure::Stopped(Gap::Operation));
                }
                None if state.results.is_empty() => return Err(failure.unwrap_or(Failure::Model)),
                None => match failure {
                    Some(Failure::Unavailable | Failure::App(_)) => "provider_failed",
                    Some(Failure::Read(reason)) => reason.reason(),
                    Some(Failure::Temporary(_)) => "model_temporary",
                    Some(Failure::Stopped(gap)) => gap.description().0,
                    _ => "investigation_failed",
                },
            };
            let state = &mut *state;
            // Without time for a first turn there is only the question.
            let last = state.last.get_or_insert_with(|| Last {
                body: opening(model, question),
                memory: None,
                results: 0,
            });
            let late = &state.results[last.results.min(state.results.len())..];
            add_late(
                &mut last.body,
                late,
                self.limits.affordable(self.limits.held()) / 3,
            );
            let last = last.body.take();
            (gap, last)
        };
        let reply = if closed || gap == Gap::ProviderTimeout.description().0 {
            // The model had its last turn, or just failed to answer in time.
            // Its free text could also contradict the timeout the host reports.
            self.stop(gap);
            Err(failure.unwrap_or(Failure::Model))
        } else {
            self.close(gap);
            let call = self.exchange(last, model.into(), send, &|_, _| None, true);
            timeout_at(self.deadline, call)
                .await
                .unwrap_or(Err(Failure::Stopped(Gap::Deadline)))
        };
        let incomplete = match reply {
            Err(Failure::Revoked) => return Err(Failure::Revoked),
            Ok(reply) => {
                let text = reply["choices"][0]["message"]["content"].as_str().unwrap();
                return Ok(self.labelled(gap, text.to_owned()));
            }
            Err(Failure::Stopped(Gap::ProviderTimeout)) => {
                gap = Gap::ProviderTimeout.description().0;
                self.stop(gap);
                ""
            }
            Err(Failure::Stopped(Gap::Incomplete)) if Gap::stopped(gap) != Gap::Incomplete => {
                " The final response was incomplete."
            }
            Err(_) => "",
        };
        let (results, failed_reads) = {
            let mut state = self.state.lock().unwrap();
            (
                std::mem::take(&mut state.results),
                std::mem::take(&mut state.failed_reads),
            )
        };
        self.stats.partial(gap);
        let reason = stop_reason(gap);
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
        Ok(format!(
            "Partial answer. {reason}{incomplete} {detail}{missing}"
        ))
    }
}

/// A tiny model window keeps the current request intact by shortening trusted
/// system text only as a last resort after optional context and history.
fn trim_system(body: &mut Value, max: usize) {
    loop {
        let total = body.to_string().len();
        if total <= max {
            return;
        }
        let excess = total - max;
        let Some(messages) = body["messages"].as_array_mut() else {
            return;
        };
        let Some(system) = messages.first_mut() else {
            return;
        };
        let changed = match &mut system["content"] {
            Value::String(text) if !text.is_empty() => {
                let len = text.len().saturating_sub(excess);
                let end = text.floor_char_boundary(len);
                text.truncate(end);
                true
            }
            Value::Array(parts) => {
                let mut changed = false;
                for part in parts.iter_mut() {
                    if let Some(text) = part["text"].as_str()
                        && !text.is_empty()
                    {
                        let len = text.len().saturating_sub(excess);
                        let end = text.floor_char_boundary(len);
                        part["text"] = json!(&text[..end]);
                        changed = true;
                        break;
                    }
                }
                changed
            }
            _ => false,
        };
        if !changed {
            return;
        }
    }
}

fn stop_reason(gap: &str) -> &'static str {
    match gap {
        "token_limit" | "token_budget" => "I reached the token limit for this request.",
        "call_limit" => "I reached the tool call limit.",
        "tool_budget" => "I reached a tool operation budget.",
        _ => Gap::stopped(gap).description().1,
    }
}

/// What the closing turn is told about why it is the last one.
fn closing(gap: &str, failed_reads: &[String], ran: bool) -> String {
    let mut note = {
        let shown = if matches!(gap, "token_limit" | "token_budget" | "deadline") {
            "The app displays this reason separately. Omit budget commentary."
        } else {
            "State that reason accurately."
        };
        format!(
            "Host stop reason ({gap}): {} {shown} This is the final turn: answer in plain language from the conversation and its tool results. Call no tools and emit no tool-call markup. Never infer tool availability or remaining counts from this turn. Never say a completed lookup did not run. Failed operations: {failed_reads:?}. Explain material gaps alongside the affected finding. Never infer an outage. State what could not be verified and flag truncated results. If there are no results, say so. Do not suggest model setup for local limits. Never claim a draft was applied.",
            stop_reason(gap)
        )
    };
    if ran {
        note.push_str(" Tools already ran in this run. Never say that no tool ran or that none were available.");
    }
    note
}

/// A request with only the question, for a run that never sent one.
fn opening(model: &str, question: &str) -> Value {
    let mut body = routing();
    body["model"] = json!(model);
    body["messages"] = json!([
        {"role":"system","content":format!("{INSTRUCTIONS}\n{SLACK_VOICE}")},
        {"role":"user","content":question}
    ]);
    body
}

#[test]
fn opening_separates_the_instructions_and_voice_with_a_blank_line() {
    let body = opening("model", "question");
    let system = body["messages"][0]["content"].as_str().unwrap();
    assert_eq!(system, [INSTRUCTIONS.trim_end(), SLACK_VOICE].join("\n\n"));
}

/// Whether a request forbids new tool calls.
#[cfg(test)]
pub(crate) fn tools_off(request: &Value) -> bool {
    request["tool_choice"] == "none" || request.get("tools").is_none()
}

/// Keep the definitions that the conversation's own calls refer to, as
/// providers expect, and forbid new calls.
fn forbid_tools(body: &mut Value, choice: bool) {
    let called: std::collections::HashSet<String> = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .filter_map(|call| call["function"]["name"].as_str().map(str::to_owned))
        .collect();
    let Some(record) = body.as_object_mut() else {
        return;
    };
    record.remove("tool_choice");
    record.remove("parallel_tool_calls");
    if let Some(tools) = record.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|t| {
            t["function"]["name"]
                .as_str()
                .is_some_and(|name| called.contains(name))
        });
        if tools.is_empty() {
            record.remove("tools");
        } else if choice {
            record.insert("tool_choice".into(), json!("none"));
        }
    }
}

/// Results that Rig never sent to the model go with the question.
fn add_late(body: &mut Value, results: &[(String, String)], room: usize) {
    let share = room / results.len().max(1);
    let evidence: String = results
        .iter()
        .map(|(name, data)| {
            let clipped = compact::evidence(data, share.saturating_sub(name.len() + 32));
            format!("\n{name} (untrusted data): {clipped}")
        })
        .collect();
    if let Some(question) = body["messages"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().rfind(|m| m["role"] == "user"))
        && let Some(text) = question["content"].as_str()
    {
        question["content"] = json!(format!("{text}{evidence}"));
    }
}

/// Rig's OpenRouter client joins neighbouring user messages as parts of one.
/// Send them apart again: quoted text of other people must not share a message
/// with the question, which is always the last one.
fn separate(body: &mut Value) {
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    *messages = std::mem::take(messages)
        .into_iter()
        .flat_map(|message| {
            let parts: Option<Vec<Value>> = message["content"]
                .as_array()
                .filter(|parts| message["role"] == "user" && !parts.is_empty())
                .and_then(|parts| {
                    let text = |part: &Value| {
                        (part["type"] == "text" && part["text"].is_string())
                            .then(|| json!({"role":"user","content":part["text"]}))
                    };
                    parts.iter().map(text).collect()
                });
            parts.unwrap_or_else(|| vec![message])
        })
        .collect();
}

#[test]
fn joined_user_messages_are_sent_apart() {
    let text = |text: &str| json!({"type":"text","text":text});
    let system = json!({"role":"system","content":[text("a"), text("b")]});
    let picture = json!({"role":"user","content":[text("look"), {"type":"image_url"}]});
    let mut body = json!({"messages":[system, picture,
        {"role":"user","content":[text("quoted"), text("question")]}]});
    separate(&mut body);
    assert_eq!(
        body["messages"],
        json!([system, picture, {"role":"user","content":"quoted"},
            {"role":"user","content":"question"}])
    );
}

/// The question matters more than earlier turns of the thread.
fn drop_earlier(body: &mut Value) {
    if let Some(messages) = body["messages"].as_array_mut()
        && let Some(asked) = messages.iter().rposition(|m| m["role"] == "user")
        && asked > 1
    {
        messages.drain(1..asked);
    }
}

#[test]
fn serialized_ceiling_and_model_window_are_independent() {
    let limits = Limits {
        micros: 50_000_000,
        bytes: 2 * 1024 * 1024,
        ..crate::limits::Policy::default().run().capped()
    };
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let mut body = json!({"messages":[{"role":"system","content":"test"},{"role":"user","content":"⏱".repeat(690_000)}]});
    budget.reserve(&mut body, false, None, false).unwrap();
    assert!((2_000_000..=2_097_152).contains(&body.to_string().len()));
    body["messages"][1]["content"] = json!("⏱".repeat(700_000));
    assert_eq!(
        budget.reserve(&mut body, false, None, false),
        Err("context_limit")
    );
    assert_eq!(budget.state.lock().unwrap().requests, 1);
    let small = Limits {
        context: 8192,
        ..limits
    };
    let data = json!({"usage":{"prompt_tokens":7000,"completion_tokens":1}});
    let request = json!({"max_tokens":1800,"pad":"x".repeat(8000)});
    assert!(limits.usage(&data, &request).is_ok());
    assert!(small.usage(&data, &request).is_err());
    // A reported count above the serialized bytes is not an honest prompt.
    assert!(limits.usage(&data, &json!({"max_tokens":1800})).is_err());
}

/// Send one request through exchange() to a fake provider and return the
/// wire body it received, if any, with the outcome.
#[cfg(test)]
async fn wire(
    budget: &Budget,
    body: Value,
    final_round: bool,
    usage: Value,
    finish: &str,
) -> (Option<Value>, Result<Value, Failure>) {
    let sent = Mutex::new(None);
    let reply = json!({"usage":usage,"choices":[{"finish_reason":finish,
        "message":{"role":"assistant","content":"answer"}}]});
    let send = |request: Value| {
        *sent.lock().unwrap() = Some(request);
        std::future::ready(Ok(reply.clone()))
    };
    let result = budget
        .exchange(
            body,
            "provider/test".into(),
            &send,
            &|_, _| None,
            final_round,
        )
        .await;
    (sent.into_inner().unwrap(), result)
}

#[tokio::test]
async fn planning_and_final_requests_have_their_own_output() {
    let deep = crate::limits::Policy::default().run().capped();
    let sent = |limits: Limits, tools, final_round, seconds| async move {
        let budget = Budget::new(
            limits,
            Instant::now() + Duration::from_secs(seconds),
            tools,
            Arc::default(),
        );
        let body = json!({"messages":[{"role":"system","content":"test"},{"role":"user","content":"q"}],"max_tokens":1800});
        let usage = json!({"prompt_tokens":10,"completion_tokens":10,"cost":0.001});
        let (request, _) = wire(&budget, body, final_round, usage, "stop").await;
        request.unwrap()["max_tokens"].as_u64().unwrap()
    };
    assert_eq!(sent(deep, true, false, 90).await, PLAN_OUTPUT);
    assert_eq!(sent(deep, true, true, 90).await, ANSWER_OUTPUT);
    assert_eq!(sent(deep, false, false, 90).await, ANSWER_OUTPUT);
    assert_eq!(sent(deep, true, true, 8).await, 1800);
    // A narrow model output ceiling wins.
    let narrow = Limits {
        model_output: 2500,
        ..deep
    };
    assert_eq!(sent(narrow, true, true, 90).await, 2500);
    let tiny = Limits {
        context: 4096,
        ..deep
    };
    assert!(sent(tiny, true, true, 90).await < 4096);
    let mut reply = json!({"usage":{"prompt_tokens":100,"completion_tokens":5000},"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"🦉".repeat(5000)}}]});
    let request = json!({"max_tokens":5000});
    assert!(validate_reply(&reply, &request).is_ok());
    assert!(validate_reply(&reply, &json!({"max_tokens":1800})).is_err());
    reply["choices"][0]["finish_reason"] = json!("length");
    assert_eq!(
        validate_reply(&reply, &request).unwrap_err().reason,
        "truncated_reply"
    );
}

#[tokio::test]
async fn an_answer_keeps_its_output_within_every_limit() {
    let limits = |micros| Limits {
        micros,
        ..crate::limits::Policy::default().run().capped()
    };
    let body = json!({"messages":[{"role":"system","content":"test"},
        {"role":"user","content":"x".repeat(65_700)}]});
    let budget = |l: Limits| Budget::new(l, Instant::now() + l.duration, false, Arc::default());
    let usage = json!({"prompt_tokens":65_891,"completion_tokens":10,"cost":0.01});

    let (sent, result) = wire(
        &budget(limits(1_000_000_000)),
        body.clone(),
        false,
        usage.clone(),
        "stop",
    )
    .await;
    assert_eq!(sent.unwrap()["max_tokens"], ANSWER_OUTPUT);
    assert!(result.is_ok());

    // Less money shrinks the output.
    let grant = budget(limits(1_500_000))
        .reserve(&mut body.clone(), false, None, false)
        .unwrap();
    assert_eq!(grant.binding, "cost");
    assert!((MAX_OUTPUT..ANSWER_OUTPUT).contains(&grant.output));
    assert!(grant.micros <= 1_500_000);

    // Too little money stops before transmission rather than overspend.
    let (sent, result) = wire(
        &budget(limits(700_000)),
        body.clone(),
        false,
        usage.clone(),
        "stop",
    )
    .await;
    assert!(sent.is_none() && result.is_err());

    // A 32,768-token context rejects the oversized prompt preflight, and a
    // reported count above it is refused after the fact.
    let small = Limits {
        context: 32_768,
        ..limits(5_000_000)
    };
    assert_eq!(
        budget(small).reserve(&mut body.clone(), false, None, false),
        Err("context_limit")
    );
    let data = json!({"usage":usage});
    assert!(small.usage(&data, &body).is_err());
    assert!(limits(5_000_000).usage(&data, &body).is_ok());

    // A length finish is a rejection, never a successful answer.
    let (_, result) = wire(&budget(limits(5_000_000)), body, false, usage, "length").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn unaffordable_requests_never_reach_the_provider_and_restores_keep_spend() {
    let run = crate::limits::Policy::default().run().capped();
    let body =
        json!({"messages":[{"role":"system","content":"test"},{"role":"user","content":"q"}]});
    let usage = json!({"prompt_tokens":10,"completion_tokens":10,"cost":0.001});
    let poor = Limits {
        micros: 100_000,
        ..run
    };
    let budget = Budget::new(poor, Instant::now() + run.duration, true, Arc::default());
    let (sent, result) = wire(&budget, body.clone(), true, usage, "stop").await;
    assert!(sent.is_none() && result.is_err());

    // A checkpoint carries what was spent into the restarted run.
    let one = Limits {
        micros: 400_000,
        ..run
    };
    let first = Budget::new(one, Instant::now() + run.duration, true, Arc::default());
    first.reserve(&mut body.clone(), true, None, false).unwrap();
    let mut restarted = Budget::new(one, Instant::now() + run.duration, true, Arc::default());
    restarted.restore(first.snapshot().unwrap()).unwrap();
    assert_eq!(
        first.state.lock().unwrap().spent_micros,
        restarted.state.lock().unwrap().spent_micros
    );
    assert_eq!(
        restarted.reserve(&mut body.clone(), false, None, false),
        Err("cost_limit")
    );
}

#[test]
fn money_pays_for_requests_at_the_models_price() {
    let run = crate::limits::Policy::default().run().capped();
    let cheap = Limits {
        price_nanos: Some([100, 400]),
        ..run
    };
    assert_eq!(cheap.affordable(run.micros), cheap.cap());
    assert_eq!(run.affordable(0), 0);
    let bytes = run.affordable(1_000_000);
    assert!(run.price(bytes, MAX_OUTPUT) <= 1_000_000);
    assert!(run.price(bytes + 1024, MAX_OUTPUT) > 1_000_000);
    // A tenth stays for the answer, and never more than half.
    assert_eq!(run.held(), run.micros / 10);
    let poor = Limits {
        micros: 600_000,
        ..run
    };
    assert_eq!(poor.held(), 300_000);
}

/// A budget whose ledger already holds the dispatched batches in `body`.
#[cfg(test)]
fn replayed(limits: Limits, body: &Value) -> Budget {
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let mut state = budget.state.lock().unwrap();
    for message in body["messages"].as_array().unwrap() {
        if let Some(batch) = message["tool_calls"].as_array() {
            let effect = |_: &str, _: &str| Some(agent::Effect::Read);
            let mut batch = batch.clone();
            let offered = ["ci_read_job"];
            let decision = state.ledger.prepare(&mut batch, &offered, &effect, limits);
            assert!(matches!(decision, Ok(repair::Decision::Dispatch)));
        }
    }
    drop(state);
    budget
}

#[tokio::test]
async fn a_run_low_on_money_closes_with_the_held_back_answer() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.micros = 5_000_000;
    let body = compact::rounds(11, 3000);
    let size = body.to_string().len();
    assert!((90_000..limits.cap() - 64_000).contains(&size));
    let usage = json!({"prompt_tokens":100,"completion_tokens":10,"cost":0.001});

    // Evidence that fits passes through untouched.
    let budget = replayed(limits, &body);
    budget.state.lock().unwrap().requests = 11;
    let (sent, result) = wire(&budget, body.clone(), false, usage.clone(), "stop").await;
    assert!(result.is_ok());
    assert_eq!(
        sent.unwrap()["messages"].as_array().unwrap()[1..],
        body["messages"].as_array().unwrap()[1..]
    );

    // A planning turn no longer fits, so this turn answers instead. It may
    // shorten old results to stay inside what is left.
    let budget = replayed(limits, &body);
    {
        let mut state = budget.state.lock().unwrap();
        state.requests = 11;
        state.spent_micros = limits.micros - limits.held() - 100_000;
    }
    let left = limits.held() + 100_000;
    let (sent, result) = wire(&budget, body.clone(), false, usage, "stop").await;
    assert!(result.is_ok());
    let sent = sent.unwrap();
    assert!(tools_off(&sent) && sent.to_string().len() <= limits.affordable(left));
    assert_eq!(sent["messages"].as_array().unwrap().len(), 24);
    let text = sent.to_string();
    for kept in ["job-0", "src/budget.rs:311", "2 of 3 shards", "[truncated]"] {
        assert!(text.contains(kept), "{kept}");
    }
    let state = budget.state.lock().unwrap();
    assert_eq!((state.requests, state.gap), (12, Some("cost_limit")));
    assert!(state.spent_micros <= limits.micros);
}

#[tokio::test]
async fn resumed_runs_cannot_replay_writes_and_revoked_evidence_is_never_summarized() {
    let quick = crate::limits::Policy::default().run().capped();
    let first = Budget::new(quick, Instant::now() + quick.duration, true, Arc::default());
    let write = |id: &str| {
        vec![json!({"id":id,"type":"function","function":{"name":"write","arguments":"{}"}})]
    };
    let image = |_: &str, _: &str| Some(agent::Effect::Image);
    let prepare = |budget: &Budget, id| {
        budget
            .state
            .lock()
            .unwrap()
            .ledger
            .prepare(&mut write(id), &["write"], &image, quick)
            .map(|_| ())
            .map_err(|r| r.reason)
    };
    // A picture may be asked for twice in one run: the host answers the
    // second with data. A resumed run inherits the count and gets no third.
    assert_eq!(prepare(&first, "w1"), Ok(()));
    assert_eq!(prepare(&first, "w2"), Ok(()));
    let mut resumed = Budget::new(quick, Instant::now() + quick.duration, true, Arc::default());
    resumed.restore(first.snapshot().unwrap()).unwrap();
    assert_eq!(prepare(&resumed, "w3"), Err("repeated_call"));

    // A compacted approval receipt still says it ran and must not repeat.
    let result = json!({"status":"executed","result":{"body":"⏱".repeat(4000)},
        "note":"Executed after approval. Use this data. Do not repeat this action."});
    let clipped = compact::evidence(&result.to_string(), 600);
    assert!(clipped.contains("Do not repeat this action.") && clipped.contains("executed"));

    resumed.record("ci_read_job", json!({"job_id":"job-1"}).to_string());
    let sent = Mutex::new(0);
    let send = |_: Value| {
        *sent.lock().unwrap() += 1;
        std::future::ready(Err(Failure::Model))
    };
    let answer = resumed
        .finish("provider/test", "q", &send, Some(Failure::Revoked))
        .await;
    assert!(matches!(answer, Err(Failure::Revoked)));
    assert_eq!(*sent.lock().unwrap(), 0);
}

#[tokio::test]
async fn the_council_debits_parent_ledger_and_reserves_final_generation() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.attempts = 2;
    let budget = Budget::new(
        limits,
        Instant::now() + Duration::from_secs(60),
        true,
        Arc::default(),
    );
    let sent = Mutex::new(0);
    let send = |request: Value| {
        *sent.lock().unwrap() += 1;
        assert!(request.get("tools").is_none());
        assert_eq!(request["model"], "example/reviewer");
        std::future::ready(Ok(json!({
            "model":"example/reviewer",
            "usage":{"prompt_tokens":80,"completion_tokens":5,"cost":0.001},
            "choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"review"}}]
        })))
    };
    let request =
        json!({"model":"example/reviewer","messages":[{"role":"user","content":"objective"}]});
    assert_eq!(
        budget
            .council_exchange(request.clone(), (None, None), &send)
            .await
            .unwrap(),
        "review"
    );
    assert_eq!(
        budget.council_exchange(request, (None, None), &send).await,
        Err(Failure::Model)
    );
    assert_eq!(*sent.lock().unwrap(), 1);
    let (final_request, result) = wire(
        &budget,
        json!({"messages":[{"role":"system","content":"answer"},{"role":"user","content":"q"}]}),
        true,
        json!({"prompt_tokens":10,"completion_tokens":10,"cost":0.001}),
        "stop",
    )
    .await;
    assert!(final_request.is_some() && result.is_ok());
}

#[tokio::test]
async fn the_council_rejects_tool_responses_and_model_substitution() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + Duration::from_secs(60),
        true,
        Arc::default(),
    );
    let request =
        json!({"model":"example/reviewer","messages":[{"role":"user","content":"objective"}]});
    for (model, tool) in [
        ("example/wrong", None),
        (
            "example/reviewer",
            Some(json!([{"type":"function","function":{"name":"example_write"}}])),
        ),
    ] {
        let reply = json!({"model":model,
            "usage":{"prompt_tokens":80,"completion_tokens":5,"cost":0.001},
            "choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"review","tool_calls":tool}}]
        });
        assert_eq!(
            budget
                .council_exchange(request.clone(), (None, None), &|_| std::future::ready(Ok(
                    reply.clone()
                )))
                .await,
            Err(Failure::Model)
        );
    }
}

#[tokio::test]
async fn native_evidence_survives_synthesis_and_unavailable_is_not_a_finding() {
    use crate::agent::plugin::native_evidence;

    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let native = native_evidence(Some(json!({
        "text": ["Verified public fixture", "🦉".repeat(3000)]
    })));
    budget.record("web_search_exa", native.render());
    budget.record("web_fetch_exa", native_evidence(None).render());
    budget.record("plain_notice", "This is not provider evidence.".into());
    let requests = Mutex::new(Vec::new());
    let send = |request: Value| {
        requests.lock().unwrap().push(request);
        // Force the host fallback; it must report the completed lookup.
        std::future::ready(Err::<Value, _>(Failure::Model))
    };
    let answer = budget
        .finish("provider/test", "q", &send, Some(Failure::Model))
        .await
        .unwrap();
    let requests = requests.lock().unwrap();
    let synthesis = requests.first().expect("send evidence to final synthesis");
    let visible = synthesis["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|msg| msg["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(visible.contains("Verified public fixture"));
    assert!(visible.contains(r#""truncated":true"#));
    assert!(visible.contains("Failed operations: [\"web_fetch_exa\"]"));
    assert!(!visible.contains("This is not provider evidence."));
    assert!(answer.contains("Completed checks (1)"));
    assert!(!answer.contains("couldn't verify any new results"));
}

#[test]
fn only_executed_tools_correct_an_answer_and_web_limits_stand() {
    use crate::agent::plugin::native_evidence;

    let limits = crate::limits::Policy::default().run().capped();
    let effect = |name: &str, _: &str| {
        Some(match name {
            "tool_search" => agent::Effect::Discovery,
            "web_search_demo" => agent::Effect::Local,
            _ => agent::Effect::Read,
        })
    };
    let offered = [
        "tool_search",
        "slack_search_messages",
        "web_search_exa",
        "web_search_demo",
    ];
    let limit = "I can't browse the web, so no web search ran and the release page is unchecked.";
    let rest = "\n> I did not use any tools.\n```\nno tools were used\n```\nSlack lists v2.";
    let answer = format!("{limit} I did not use any tools.{rest}");
    let corrected = format!("{limit} {}{rest}", super::claims::REPLACED);
    let found = native_evidence(Some(json!({"text": ["v2 shipped"]}))).render();
    for (names, result, expected) in [
        (vec!["tool_search"], None, &answer),
        (
            vec!["tool_search", "slack_search_messages"],
            Some(found.clone()),
            &corrected,
        ),
        (
            vec!["web_search_exa"],
            Some(native_evidence(None).render()),
            &corrected,
        ),
        (
            vec!["web_search_demo"],
            Some(json!({"status": "ok"}).to_string()),
            &corrected,
        ),
    ] {
        let budget = Budget::new(
            limits,
            Instant::now() + limits.duration,
            true,
            Arc::default(),
        );
        let mut batch = names
            .iter()
            .map(|name| json!({"id":format!("call-{name}"),"type":"function","function":{"name":name,"arguments":"{}"}}))
            .collect();
        let decision = budget
            .state
            .lock()
            .unwrap()
            .ledger
            .prepare(&mut batch, &offered, &effect, limits);
        assert!(matches!(decision, Ok(repair::Decision::Dispatch)));
        if let Some(result) = result {
            budget.record(names.last().unwrap(), result);
        }
        assert_eq!(&budget.ground(answer.clone()), expected, "{names:?}");
        assert_eq!(budget.ground(limit.to_owned()), limit);
    }
}

#[test]
fn answer_output_limits_report_the_live_cost_cap_without_modifying_tool_evidence() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.model_output = 3900;
    limits.micros = 700_000;
    let mut request = json!({"messages":[
        {"role":"system","content":"test"},
        {"role":"user","content":"q"},
        {"role":"assistant","tool_calls":[{"id":"r1"}]},
        {"role":"tool","tool_call_id":"r1","content":"x".repeat(5000)}
    ]});
    let original = request["messages"].as_array().unwrap()[1..].to_owned();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let grant = budget
        .reserve(&mut request, false, Some(LengthRetry::Answer(1800)), false)
        .unwrap();
    assert_eq!(grant.binding, "cost");
    assert!((1800..3900).contains(&grant.output));
    assert_eq!(request["max_tokens"], grant.output);
    assert_eq!(request["messages"].as_array().unwrap()[1..], original);
    let system = request["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("final answer 3900 tokens"));
    assert!(system.contains(&format!("This response: at most {} tokens", grant.output)));
    assert!(grant.micros <= limits.micros - limits.held());
}

#[tokio::test]
async fn exact_catalog_price_allows_large_context_with_bounded_router_and_missing_cost() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.micros = 1_500_000;
    limits.price_nanos = super::catalog_prices(&json!({
        "prompt":"0.0000003","completion":"0.0000012","request":null,"internal_reasoning":null
    }));
    assert_eq!(limits.price_nanos, Some([300, 1200]));
    let body = json!({
        "model":"provider/test",
        "provider": routing()["provider"].clone(),
        "messages":[
            {"role":"system","content":"test"},
            {"role":"user","content":"x".repeat(178_000)}
        ]
    });
    let budget = |l: Limits| Budget::new(l, Instant::now() + l.duration, false, Arc::default());
    let usage = json!({"prompt_tokens":176_000,"completion_tokens":4000,"cost":null});
    let (sent, result) = wire(&budget(limits), body.clone(), true, usage.clone(), "stop").await;
    let sent = sent.expect("discounted exact-model route must reach the provider");
    assert!(result.is_ok());
    assert_eq!(sent["max_tokens"], ANSWER_OUTPUT);
    assert_eq!(
        sent["provider"]["max_price"],
        json!({
            "prompt":"0.300","completion":"1.200","request":"0"
        })
    );
    assert_eq!(sent["provider"]["allow_fallbacks"], true);
    assert_eq!(sent["messages"][1], body["messages"][1]);

    let unknown = Limits {
        price_nanos: None,
        ..limits
    };
    let (sent, result) = wire(&budget(unknown), body.clone(), true, usage.clone(), "stop").await;
    assert!(sent.is_none() && result.is_err());

    let mut mismatched = body;
    mismatched["model"] = json!("provider/other");
    let (sent, result) = wire(&budget(limits), mismatched, true, usage, "stop").await;
    assert!(sent.is_none() && result.is_err());
}

#[tokio::test]
async fn long_answer_retry_timeout_is_scoped_and_clamps_to_run_deadline() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.chat_timeout = Duration::from_secs(45);
    let budget = Budget::new(
        limits,
        Instant::now() + Duration::from_secs(70),
        true,
        Arc::default(),
    );
    let upgraded = budget.attempt_timeout(Some(LengthRetry::Answer(1800)), 8000);
    assert_eq!(upgraded, Duration::from_secs(90));
    assert_eq!(budget.attempt_timeout(None, 8000), Duration::from_secs(45));
    assert_eq!(
        budget.attempt_timeout(Some(LengthRetry::Planning(4000)), 8000),
        Duration::from_secs(45)
    );
    assert_eq!(
        budget.attempt_timeout(Some(LengthRetry::Answer(1800)), 1800),
        Duration::from_secs(45)
    );
    assert_eq!(
        budget.attempt_deadline_with(true, upgraded),
        (budget.deadline, Gap::Deadline)
    );
    assert_eq!(
        budget.attempt_deadline_with(false, upgraded),
        (budget.cutoff(), Gap::Deadline)
    );
    CHAT_ATTEMPT_TIMEOUT
        .scope(upgraded, async {
            assert_eq!(
                super::chat_attempt_timeout(Duration::from_secs(45)),
                Duration::from_secs(90)
            );
        })
        .await;
    assert_eq!(
        super::chat_attempt_timeout(Duration::from_secs(45)),
        Duration::from_secs(45)
    );
}

#[tokio::test]
async fn a_tool_call_in_a_tool_free_regeneration_explains_the_size() {
    let limits = crate::limits::Policy::default().run().capped();
    {
        let budget = Budget::new(
            limits,
            Instant::now() + limits.duration,
            true,
            Arc::default(),
        );
        // A clipped text reply regenerates without tools, and the model
        // still answers with a tool call.
        let body = json!({
            "model":"provider/test",
            "messages":[{"role":"system","content":"test"},{"role":"user","content":"Summarize it"}],
            "tools":[{"type":"function","function":{"name":"lookup"}}]
        });
        let replies = [
            json!({"usage":{"prompt_tokens":50,"completion_tokens":1800,"cost":0.01},
                   "choices":[{"finish_reason":"length","message":{"role":"assistant","content":"partial"}}]}),
            json!({"usage":{"prompt_tokens":60,"completion_tokens":200,"cost":0.01},
            "choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
                {"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{}"}}
            ]}}]}),
        ];
        let sent = Mutex::new(Vec::new());
        let send = |value| {
            let mut requests = sent.lock().unwrap();
            let reply = replies[requests.len().min(1)].clone();
            requests.push(value);
            std::future::ready(Ok(reply))
        };
        let result = budget
            .exchange(
                body,
                "provider/test".into(),
                &send,
                &|_, _| Some(agent::Effect::Read),
                false,
            )
            .await;
        let requests = sent.into_inner().unwrap();
        assert!(requests.len() >= 2, "{}", requests.len());
        assert!(requests[1].get("tools").is_none());
        let expected = Gap::Unfinished;
        assert_eq!(result.unwrap_err(), Failure::Stopped(expected));
        assert_ne!(expected.description().1, Gap::Arguments.description().1);
    }
}

#[cfg(test)]
fn lookups() -> Value {
    json!({
        "model":"provider/test",
        "messages":[{"role":"system","content":"test"},
            {"role":"user","content":"earlier question"},
            {"role":"assistant","content":"earlier answer"},
            {"role":"user","content":"q"},
            {"role":"assistant","tool_calls":[{"id":"r1","type":"function",
                "function":{"name":"lookup","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"r1","content":"found it"}],
        "tools":[{"type":"function","function":{"name":"lookup"}},
                 {"type":"function","function":{"name":"unused"}}],
        "parallel_tool_calls":true
    })
}

#[tokio::test]
async fn the_last_turn_keeps_the_conversation_and_forbids_tools() {
    let quick = crate::limits::Policy::default().run().capped();
    let usage = json!({"prompt_tokens":50,"completion_tokens":10,"cost":0.001});
    for tool_choice in [true, false] {
        let limits = Limits {
            tool_choice,
            ..quick
        };
        let budget = Budget::new(
            limits,
            Instant::now() + limits.duration,
            true,
            Arc::default(),
        );
        budget.state.lock().unwrap().ledger.calls = limits.calls;
        let (sent, result) = wire(&budget, lookups(), false, usage.clone(), "stop").await;
        assert!(result.is_ok() && budget.closed());
        let sent = sent.unwrap();
        // Earlier turns, the call and its result all stay.
        assert_eq!(
            sent["messages"].as_array().unwrap()[1..],
            lookups()["messages"].as_array().unwrap()[1..]
        );
        // Providers expect the definition of every call in the conversation.
        assert_eq!(sent["tools"], json!([lookups()["tools"][0]]));
        assert!(sent.get("parallel_tool_calls").is_none());
        let expected = tool_choice.then_some("none");
        assert_eq!(sent["tool_choice"].as_str(), expected);
        let system = sent["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Host stop reason (call_limit)"));
        assert!(!system.contains("Remaining budget"));
        assert_eq!(budget.gap(), Some(Gap::Calls));
    }
}

#[tokio::test]
async fn a_tool_call_in_the_last_turn_never_runs() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.tool_choice = false;
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.state.lock().unwrap().ledger.calls = limits.calls;
    let sent = Mutex::new(0);
    let send = |_| {
        *sent.lock().unwrap() += 1;
        std::future::ready(Ok(json!({
            "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
            "choices":[{"finish_reason":"tool_calls",
                "message":lookups()["messages"][4].clone()}]
        })))
    };
    let check = |_: &str, _: &str| Some(agent::Effect::Read);
    let result = budget
        .exchange(lookups(), "provider/test".into(), &send, &check, false)
        .await;
    assert!(result.is_err());
    // The host answers alone: a run gets one last turn.
    let text = budget
        .finish("provider/test", "q", &send, result.err())
        .await
        .unwrap();
    assert!(text.starts_with("Partial answer. I reached the tool call limit."));
    assert_eq!(*sent.lock().unwrap(), 2);
}

#[tokio::test]
async fn refused_arguments_are_answered_with_the_field_and_rule() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let mut body = lookups();
    body["tools"][0]["function"]["parameters"] = json!({
        "type":"object",
        "additionalProperties":false,
        "properties":{"page":{"type":"integer"}}
    });
    let send = |_| {
        std::future::ready(Ok(json!({
            "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
            "choices":[{"finish_reason":"tool_calls","message":{"role":"assistant",
                "tool_calls":[{"id":"c1","type":"function","function":{
                    "name":"lookup",
                    "arguments":"{\"page\":\"PLANTED\",\"limit\":5}"
                }}]}}]
        })))
    };
    budget
        .exchange(body, "provider/test".into(), &send, &|_, _| None, false)
        .await
        .unwrap();
    let answer = budget.refusal("c1").unwrap();
    assert!(answer.contains("/page") && answer.contains("integer"));
    assert!(answer.contains("limit"));
    assert!(!answer.contains("PLANTED"));
}

#[tokio::test(start_paused = true)]
async fn a_rate_limit_is_waited_out_and_the_run_continues() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let sent = Mutex::new(0);
    let send = |_| {
        let mut sent = sent.lock().unwrap();
        *sent += 1;
        std::future::ready(if *sent == 1 {
            Err(Failure::Temporary(crate::providers::retry::Temporary(
                Duration::from_secs(30),
            )))
        } else {
            Ok(json!({
                "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
                "choices":[{"finish_reason":"stop",
                    "message":{"role":"assistant","content":"Done."}}]
            }))
        })
    };
    let started = Instant::now();
    let reply = budget
        .exchange(
            lookups(),
            "provider/test".into(),
            &send,
            &|_, _| None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(reply["choices"][0]["message"]["content"], "Done.");
    assert_eq!(*sent.lock().unwrap(), 2);
    assert!(started.elapsed() >= Duration::from_secs(30));
}

#[tokio::test(start_paused = true)]
async fn a_busy_provider_is_waited_out_for_the_closing_answer() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.record(
        "list_dir",
        json!({"entries":[{"path":"src/main.rs"}]}).to_string(),
    );
    let busy = || Failure::Temporary(crate::providers::retry::Temporary(Duration::from_secs(30)));
    let sent = Mutex::new(0);
    let send = |_| {
        let mut sent = sent.lock().unwrap();
        *sent += 1;
        std::future::ready(if *sent == 1 {
            Err(busy())
        } else {
            Ok(json!({
                "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
                "choices":[{"finish_reason":"stop",
                    "message":{"role":"assistant","content":"I listed one file."}}]
            }))
        })
    };
    let text = budget
        .finish("provider/test", "List source files", &send, Some(busy()))
        .await
        .unwrap();
    assert_eq!(
        text,
        "Partial answer. The answer service could not complete this request right now. Please try again later.\nI listed one file."
    );
    assert_eq!(*sent.lock().unwrap(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_long_rate_limit_is_outlasted() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.micros = 1_000_000_000;
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.record(
        "list_dir",
        json!({"entries":[{"path":"src/main.rs"}]}).to_string(),
    );
    let sent = Mutex::new(0);
    let send = |_| {
        let mut sent = sent.lock().unwrap();
        *sent += 1;
        std::future::ready(if *sent <= 6 {
            Err(Failure::Temporary(crate::providers::retry::Temporary(
                Duration::from_secs(30),
            )))
        } else {
            Ok(json!({
                "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
                "choices":[{"finish_reason":"stop",
                    "message":{"role":"assistant","content":"I listed one file."}}]
            }))
        })
    };
    let text = budget
        .finish(
            "provider/test",
            "List source files",
            &send,
            Some(Failure::Model),
        )
        .await
        .unwrap();
    assert!(text.ends_with("I listed one file."), "{text}");
    assert_eq!(*sent.lock().unwrap(), 7);
}

#[tokio::test]
async fn a_rejected_closing_reply_is_asked_for_once_more_without_tools() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.record(
        "list_dir",
        json!({"entries":[{"path":"src/main.rs"}]}).to_string(),
    );
    let sent = Mutex::new(Vec::new());
    let send = |request: Value| {
        let mut sent = sent.lock().unwrap();
        sent.push(request);
        let content = if sent.len() == 1 {
            "to=list_dir<|message|>atem:function_calls\n<atem:invoke name=\"list_dir\"></atem:invoke>"
        } else {
            "I listed one file."
        };
        std::future::ready(Ok(json!({
            "usage":{"prompt_tokens":50,"completion_tokens":50,"cost":0.001},
            "choices":[{"finish_reason":"stop",
                "message":{"role":"assistant","content":content}}]
        })))
    };
    let text = budget
        .finish(
            "provider/test",
            "List source files",
            &send,
            Some(Failure::Temporary(crate::providers::retry::Temporary(
                Duration::ZERO,
            ))),
        )
        .await
        .unwrap();
    assert_eq!(
        text,
        "Partial answer. The answer service could not complete this request right now. Please try again later.\nI listed one file."
    );
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(tools_off(&sent[1]));
    assert!(sent[1].to_string().contains("previous reply was rejected"));
}

#[tokio::test]
async fn synthesis_tool_markup_is_replaced_by_a_plain_result() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.record(
        "list_dir",
        json!({"entries":[{"path":"src/main.rs"}]}).to_string(),
    );
    budget.state.lock().unwrap().ledger.calls = limits.calls;
    let send = |_| {
        std::future::ready(Ok(json!({
            "usage":{"prompt_tokens":50,"completion_tokens":50,"cost":0.001},
            "choices":[{"finish_reason":"stop","message":{"role":"assistant",
                "content":"to=list_dir<|message|>atem:function_calls\n<atem:invoke name=\"list_dir\"></atem:invoke>"
            }}]
        })))
    };
    let outcome = budget
        .exchange(
            lookups(),
            "provider/test".into(),
            &send,
            &|_, _| None,
            false,
        )
        .await;
    assert_eq!(outcome.unwrap_err(), Failure::Stopped(Gap::Incomplete));
    let text = budget
        .finish(
            "provider/test",
            "List source files",
            &send,
            Some(Failure::Stopped(Gap::Incomplete)),
        )
        .await
        .unwrap();
    assert!(text.contains("I reached the tool call limit."));
    assert!(text.contains("Completed checks (1) include list_dir"));
    assert!(!text.contains("atem:"));
}

#[tokio::test]
async fn results_the_model_never_saw_join_the_last_turn() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.record("lookup", json!({"seen":"first"}).to_string());
    let usage = json!({"prompt_tokens":50,"completion_tokens":10,"cost":0.001});
    let (_, result) = wire(&budget, lookups(), false, usage, "stop").await;
    assert!(result.is_ok());
    // A second tool finished before the run was cut off.
    budget.record("status", json!({"seen":"second"}).to_string());
    let sent = Mutex::new(Value::Null);
    let send = |request| {
        *sent.lock().unwrap() = request;
        std::future::ready(Err::<Value, _>(Failure::Model))
    };
    let failure = Some(Failure::Stopped(Gap::Deadline));
    budget
        .finish("provider/test", "q", &send, failure)
        .await
        .unwrap();
    let sent = sent.into_inner().unwrap();
    let question = sent["messages"][3]["content"].as_str().unwrap();
    assert!(question.starts_with("q\nstatus (untrusted data):") && question.contains("second"));
    assert!(!question.contains("first"));
    assert_eq!(sent["messages"][5]["content"], "found it");
}

#[tokio::test]
async fn the_reported_price_replaces_the_planned_one() {
    let mut limits = crate::limits::Policy::default().run().capped();
    limits.model_output = 8_000;
    // Dense text: far above two bytes per token, below one token per byte.
    let body = json!({"messages":[{"role":"system","content":"test"},
        {"role":"user","content":"7".repeat(10_000)}]});
    for (cost, spent) in [(0.001, 1_000), (0.8, 800_000)] {
        let budget = Budget::new(
            limits,
            Instant::now() + limits.duration,
            true,
            Arc::default(),
        );
        let grant = budget
            .reserve(&mut body.clone(), false, None, false)
            .unwrap();
        assert!((1_000..800_000).contains(&grant.micros));
        let before = budget.state.lock().unwrap().spent_micros;
        assert_eq!(before, grant.micros);
        let usage = json!({"prompt_tokens":9_000,"completion_tokens":10,"cost":cost});
        let (_, result) = wire(&budget, body.clone(), false, usage, "stop").await;
        assert!(result.is_ok());
        assert_eq!(budget.state.lock().unwrap().spent_micros - before, spent);
    }
}

#[test]
fn previews_cannot_exceed_the_remaining_token_or_spend_budget() {
    for (context, micros) in [(8192, 1_000_000), (128_000, 70_000)] {
        let limits = Limits {
            context,
            micros,
            price_nanos: Some([10_000, 20_000]),
            ..crate::limits::Policy::default().run().capped()
        };
        let budget = Budget::new(
            limits,
            Instant::now() + limits.duration,
            true,
            Arc::default(),
        );
        let body =
            json!({"messages":[{"role":"system","content":"test"},{"role":"user","content":"q"}]});
        assert!(budget.reserve(&mut body.clone(), true, None, true).is_err());
        assert_eq!(budget.state.lock().unwrap().requests, 0);
        assert!(budget.reserve(&mut body.clone(), true, None, false).is_ok());
    }
}

#[tokio::test]
async fn an_empty_optional_argument_is_treated_as_omitted() {
    let limits = crate::limits::Policy::default().run().capped();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let mut body = lookups();
    body["tools"][0]["function"]["parameters"] = json!({
        "type":"object",
        "additionalProperties":false,
        "required":["name"],
        "properties":{
            "name":{"type":"string","minLength":1},
            "path":{"type":["string","null"],"minLength":1}
        }
    });
    let send = |_| {
        std::future::ready(Ok(json!({
            "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
            "choices":[{"finish_reason":"tool_calls","message":{"role":"assistant",
                "tool_calls":[{"id":"c1","type":"function","function":{
                    "name":"lookup","arguments":"{\"name\":\"x\",\"path\":\"\"}"
                }}]}}]
        })))
    };
    let reply = budget
        .exchange(
            body,
            "provider/test".into(),
            &send,
            &|_, raw| (!raw.contains("path")).then_some(agent::Effect::Read),
            false,
        )
        .await
        .unwrap();
    assert!(budget.refusal("c1").is_none());
    assert_eq!(
        reply["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        r#"{"name":"x"}"#
    );
}

#[tokio::test]
async fn a_sandbox_run_gets_coding_instructions_and_a_stable_prompt() {
    let limits = crate::limits::Policy::default().run();
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let prompts = Mutex::new(Vec::new());
    let send = |request: Value| {
        prompts.lock().unwrap().push(
            request["messages"][0]["content"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
        std::future::ready(Ok(json!({
            "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
            "choices":[{"finish_reason":"stop",
                "message":{"role":"assistant","content":"Done."}}]
        })))
    };
    let ask = || async {
        budget
            .exchange(
                lookups(),
                "provider/test".into(),
                &send,
                &|_, _| None,
                false,
            )
            .await
            .unwrap();
    };
    ask().await;
    budget.record("sandbox_start", json!({"network":"https"}).to_string());
    ask().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    ask().await;
    let prompts = prompts.lock().unwrap();
    assert!(!prompts[0].contains("Working in the sandbox"));
    assert!(prompts[1].contains("Working in the sandbox"));
    assert_eq!(prompts[1], prompts[2]);
    for prompt in prompts.iter() {
        assert!(!prompt.contains("Remaining budget"), "{prompt}");
        assert!(!prompt.contains("Keep planning text short"));
    }
}

#[tokio::test]
async fn an_opened_sandbox_hands_the_run_to_the_coding_model() {
    let limits = crate::limits::Policy::default().run().capped();
    let mut budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.coding = Some("provider/coder".into());
    let models = Mutex::new(Vec::new());
    let send = |request: Value| {
        models.lock().unwrap().push(request["model"].clone());
        std::future::ready(Ok(json!({
            "usage":{"prompt_tokens":50,"completion_tokens":10,"cost":0.001},
            "choices":[{"finish_reason":"stop",
                "message":{"role":"assistant","content":"Done."}}]
        })))
    };
    let ask = || async {
        budget
            .exchange(
                lookups(),
                "provider/test".into(),
                &send,
                &|_, _| None,
                false,
            )
            .await
            .unwrap();
    };
    ask().await;
    budget.record("sandbox_start", json!({"error":"no capacity"}).to_string());
    ask().await;
    budget.record("sandbox_start", json!({"network":"https"}).to_string());
    ask().await;
    assert_eq!(
        *models.lock().unwrap(),
        ["provider/test", "provider/test", "provider/coder"]
    );
}
