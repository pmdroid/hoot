use super::*;
use agent::Gap;
use std::{sync::Mutex, time::Duration};
use tokio::time::{Instant, timeout_at};

fn reported_tokens(usage: &Value) -> u64 {
    usage["prompt_tokens"]
        .as_u64()
        .unwrap_or_default()
        .saturating_add(usage["completion_tokens"].as_u64().unwrap_or_default())
        .max(usage["total_tokens"].as_u64().unwrap_or_default())
}

/// What one request may spend. `input` is its serialized size plus framing,
/// the most tokens it can hold. `debit` uses the planning estimate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Grant {
    pub left: usize,
    pub input: usize,
    pub output: u64,
    pub debit: usize,
    /// The term that bound `output`, logged as fixed metadata.
    pub binding: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LengthRetry {
    Planning(u64),
    Artifact(u64),
    Answer(u64),
}

impl LengthRetry {
    fn phase(self) -> &'static str {
        match self {
            Self::Planning(_) => "planning_retry",
            Self::Artifact(_) => "artifact_retry",
            Self::Answer(_) => "answer_retry",
        }
    }

    fn previous(self) -> u64 {
        match self {
            Self::Planning(cap) | Self::Artifact(cap) | Self::Answer(cap) => cap,
        }
    }
}

fn output_guidance(
    limits: Limits,
    cap: u64,
    retry: Option<LengthRetry>,
    artifact_pending: bool,
) -> String {
    let planning = (if artifact_pending {
        ARTIFACT_OUTPUT
    } else {
        MAX_OUTPUT
    })
    .min(limits.model_output);
    let answer = limits.final_tokens.max(MAX_OUTPUT).min(limits.model_output);
    // A rough English estimate, not a promise for code or other languages.
    let words = |n: u64| n.saturating_mul(3) / 4;
    let mut notice = format!(
        "Run output ceilings: planning {planning} tokens (~{} words); final answer {answer} tokens (~{} words). This response: at most {cap} tokens (~{} words), including any reasoning. Keep planning text short. Use an offered progress tool for public updates.",
        words(planning),
        words(answer),
        words(cap)
    );
    if matches!(retry, Some(LengthRetry::Answer(_))) {
        notice.push_str(
            " The previous answer was cut off and discarded. Write a new, complete answer within this cap. Use the supplied conversation and tool results; do not call tools or repeat actions.",
        );
    }
    if artifact_pending {
        notice.push_str(" Put compact HTML and CSS only in the artifact tool arguments, then render it. Never paste markup in the Slack answer.");
        if matches!(retry, Some(LengthRetry::Artifact(_))) {
            notice.push_str(" The previous generation was cut off and discarded. Use the selected artifact tool now, without writing prose or repeating a completed tool call.");
        }
    }
    notice
}

fn append_system(prompt: &mut Value, report: &str) -> Result<(), &'static str> {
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

/// Remaining input for one planning request after its output, framing,
/// tool schemas and the synthesis reserve, in each unit separately.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Allowance {
    pub bytes: usize,
    pub tokens: usize,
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

    /// Answer and bounded-price planning requests must afford the output floor.
    pub(super) fn phase_cap(self, answer: bool, synthesis: bool) -> usize {
        let floor = MAX_OUTPUT.min(self.model_output);
        let [prompt, output] = self.rates();
        let available = self
            .per_request
            .saturating_mul(1000)
            .saturating_sub(floor.saturating_mul(output));
        let affordable = available.checked_div(prompt).unwrap_or(u64::MAX);
        let mut cap = self.cap();
        if answer || self.price_nanos.is_some() {
            cap = cap.min(usize::try_from(affordable).unwrap_or(usize::MAX));
        }
        if synthesis {
            // Do not reserve the entire token ledger for synthesis, even if
            // the model can accept it on a larger or inexpensive route.
            let held_output = self.final_tokens.max(MAX_OUTPUT).min(self.model_output) as usize;
            let room = (self.tokens / 2).saturating_sub(held_output);
            cap = cap.min(room.saturating_mul(BYTES_PER_TOKEN));
        }
        cap
    }
    /// Tokens reserved for one request: its input estimate plus output.
    pub(crate) fn debit(self, input: usize, output: u64) -> usize {
        input
            .saturating_add(usize::try_from(output).unwrap_or(usize::MAX))
            .min(self.context)
    }
    /// The largest synthesis reservation, held back from every planning turn.
    pub(crate) fn synthesis_debit(self) -> usize {
        let output = self.final_tokens.max(MAX_OUTPUT).min(self.model_output);
        self.debit(tokens(self.phase_cap(true, true)), output)
    }
    /// The smallest run allowance Policy::load accepts: one planning turn
    /// as large as synthesis input, plus the held-back synthesis.
    pub(crate) fn minimum_run_tokens(self) -> usize {
        // Preserve the minimum startup allowance for a compact answer. A
        // larger request-dollar cap can increase runtime input headroom, but
        // should not make an existing smaller run-token setting invalid.
        let baseline = Self {
            per_request: self.per_request.min(PER_REQUEST),
            price_nanos: None,
            ..self
        };
        let input = tokens(baseline.phase_cap(true, false));
        self.debit(input, MAX_OUTPUT).saturating_add(self.debit(
            input,
            self.final_tokens.max(MAX_OUTPUT).min(self.model_output),
        ))
    }
    /// Remaining input after `used` run tokens, framing, schemas, output
    /// and, for planning turns, the held-back synthesis.
    pub(crate) fn allowance(
        self,
        used: usize,
        schema_bytes: usize,
        output: u64,
        hold: bool,
    ) -> Allowance {
        let output = usize::try_from(output).unwrap_or(usize::MAX);
        let overhead = FRAMING
            .saturating_add(tokens(schema_bytes))
            .saturating_add(output);
        let held = if hold { self.synthesis_debit() } else { 0 };
        let left = self
            .tokens
            .saturating_sub(used)
            .saturating_sub(held)
            .min(self.context)
            .saturating_sub(overhead);
        let bytes = self
            .cap()
            .min(
                self.context
                    .saturating_sub(output)
                    .saturating_mul(BYTES_PER_TOKEN),
            )
            .saturating_sub(FRAMING.saturating_add(schema_bytes));
        Allowance {
            bytes,
            tokens: left,
        }
    }
    /// Choose the output for a request of `input` serialized bytes.
    /// Unknown-price planning keeps its existing reported-cost validation.
    fn output(
        self,
        input: usize,
        run: usize,
        target: (&'static str, u64),
        priced: bool,
    ) -> Result<(u64, &'static str), &'static str> {
        let room = |n: usize| n.checked_sub(tokens(input)).map_or(0, |n| n as u64);
        let [prompt, output] = self.rates();
        let remaining = self
            .per_request
            .saturating_mul(1000)
            .checked_sub((input as u64).saturating_mul(prompt));
        let cost = remaining.map_or(0, |n| n.checked_div(output).unwrap_or(u64::MAX));
        let terms = [
            target,
            ("model_output", self.model_output),
            ("context", room(self.context)),
            ("run_tokens", room(run)),
            (
                "cost",
                if priced || self.price_nanos.is_some() {
                    cost
                } else {
                    u64::MAX
                },
            ),
        ];
        let (binding, output) = terms.into_iter().min_by_key(|t| t.1).unwrap();
        // Never round up past a binding constraint to reach the floor.
        if output < MAX_OUTPUT.min(self.model_output) {
            return Err(match binding {
                "cost" => "cost_limit",
                "run_tokens" => "token_limit",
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
        let debit = self.debit(bytes, output);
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
const FINAL_TIME: Duration = Duration::from_secs(13);
const TRUNCATED_PLANNING_OUTPUT: u64 = 4000;
const ARTIFACT_OUTPUT: u64 = 4000;
const ARTIFACT_RETRY_OUTPUT: u64 = 8000;
const ARTIFACT_CREATE: &str = "artifact_create_html";
const ARTIFACT_RENDER: &str = "artifact_render_png";
const ARTIFACT_REVISE: &str = "artifact_revise";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArtifactStep {
    Create,
    Revise,
    ReviseOrCreate,
    Render,
}

impl ArtifactStep {
    fn selected(self) -> Option<&'static str> {
        match self {
            Self::Create => Some(ARTIFACT_CREATE),
            Self::Revise => Some(ARTIFACT_REVISE),
            Self::Render => Some(ARTIFACT_RENDER),
            Self::ReviseOrCreate => None,
        }
    }

    fn accepts(self, name: &str) -> bool {
        self.selected().map_or_else(
            || matches!(name, ARTIFACT_REVISE | ARTIFACT_CREATE),
            |selected| name == selected,
        )
    }
}

/// The messages after the question being answered. Anything before it is an
/// earlier turn of the thread, with calls this run never made.
pub(super) fn current_turn(messages: &Value) -> &[Value] {
    let messages = messages.as_array().map(Vec::as_slice).unwrap_or_default();
    let asked = messages.iter().rposition(|m| m["role"] == "user");
    &messages[asked.map_or(0, |at| at + 1)..]
}

/// Whether any earlier round of this request called an artifact tool. Read
/// from the host-built conversation, never from model text.
fn artifact_called(body: &Value) -> bool {
    current_turn(&body["messages"])
        .iter()
        .filter(|message| message["role"] == "assistant")
        .flat_map(|message| message["tool_calls"].as_array().into_iter().flatten())
        .any(|call| {
            call["function"]["name"].as_str().is_some_and(|name| {
                matches!(name, ARTIFACT_CREATE | ARTIFACT_RENDER | ARTIFACT_REVISE)
            })
        })
}

pub(super) const PER_REQUEST: u64 = 720_000;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct State {
    ledger: repair::Ledger,
    requests: usize,
    batches: usize,
    spent_micros: u64,
    tokens: usize,
    results: Vec<(String, String)>,
    failed_reads: Vec<String>,
    planning_retry_used: bool,
    answer_retry_used: bool,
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
    limits: Limits,
    state: Mutex<State>,
    deadline: Instant,
    pub(super) tools: bool,
    stats: Arc<agent::Stats>,
    pub(crate) history: Option<Arc<crate::worker::Initial>>,
    pub(crate) recall: Option<Arc<(crate::App, crate::Job)>>,
    /// The run's mark for content the requester did not type.
    pub(crate) behavior_guidance: Option<String>,
    pub(crate) artifact_requested: bool,
    /// The run's host notes. A stored visual opened by `artifact_revise`
    /// makes this a visual run even when the request named no visual.
    pub(crate) visual: Option<Arc<Mutex<agent::Notes>>>,
    /// The request carries evidence from a tool the host already ran.
    pub(crate) supplied: bool,
}

impl Budget {
    pub fn new(limits: Limits, deadline: Instant, tools: bool, stats: Arc<agent::Stats>) -> Self {
        Self {
            limits,
            state: Mutex::default(),
            history: None,
            recall: None,
            behavior_guidance: None,
            artifact_requested: false,
            visual: None,
            supplied: false,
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
        let cap = self.limits.phase_cap(!self.tools, false) / 2;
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
            self.deadline - FINAL_TIME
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
            normal.saturating_mul(2).min(Duration::from_secs(120))
        } else {
            normal
        }
    }

    /// A visual run: the person asked Hoot for a visual, or this run opened a
    /// stored one to change it. `artifact_revise` is offered on every tool
    /// run, so being offered alone never counts.
    fn visual_run(&self) -> bool {
        self.artifact_requested
            || self
                .visual
                .as_ref()
                .is_some_and(|notes| notes.lock().unwrap().revises.is_some())
    }

    fn artifact_next(&self, body: &Value) -> Option<ArtifactStep> {
        if !self.tools || !(self.visual_run() || artifact_called(body)) {
            return None;
        }
        let offered = |name: &str| {
            body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|def| def["function"]["name"] == name))
        };
        if !offered(ARTIFACT_CREATE) || !offered(ARTIFACT_RENDER) {
            return None;
        }
        let mut next = if offered(ARTIFACT_REVISE) {
            ArtifactStep::ReviseOrCreate
        } else {
            ArtifactStep::Create
        };
        let turn = current_turn(&body["messages"]);
        for message in turn {
            if message["role"] != "assistant" {
                continue;
            }
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                if repair::skipped(turn, &call["id"]) {
                    continue;
                }
                match call["function"]["name"].as_str() {
                    Some(ARTIFACT_REVISE) => next = ArtifactStep::Create,
                    Some(ARTIFACT_CREATE) => next = ArtifactStep::Render,
                    // A generated image is this message's one visual.
                    Some(ARTIFACT_RENDER | crate::images::TOOL) => return None,
                    _ => {}
                }
            }
        }
        // Respect a previously forced tool choice; this is not a way for a
        // visual request to override a separate, scoped host decision.
        let choice = &body["tool_choice"];
        if choice.is_null() || choice == "auto" || choice == "required" {
            return Some(next);
        }
        match choice["function"]["name"]
            .as_str()
            .filter(|name| next.accepts(name))?
        {
            ARTIFACT_CREATE => Some(ArtifactStep::Create),
            ARTIFACT_REVISE => Some(ArtifactStep::Revise),
            ARTIFACT_RENDER => Some(ArtifactStep::Render),
            _ => None,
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

    /// Host-recorded activity a final answer must not deny.
    pub(crate) fn ran(&self) -> super::claims::Ran {
        let (calls, search) = self.state.lock().unwrap().ledger.dispatched();
        super::claims::Ran {
            tools: calls > 0 || self.supplied,
            search,
        }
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
        let ran = self.ran().tools;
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
        match gap {
            "token_limit" | "token_budget" | "deadline" => {
                self.stats.partial(gap);
                format!("Partial answer. {}\n{text}", stop_reason(gap))
            }
            "memory_arguments" => format!("{text}\n\n{}", stop_reason(gap)),
            _ => text,
        }
    }

    /// The preflight input allowance for one planning turn. reserve()
    /// derives its compaction target from the same calculation.
    #[cfg(test)]
    pub(crate) fn allowance(&self, schema_bytes: usize, output: u64) -> Allowance {
        let used = self.state.lock().unwrap().tokens;
        self.limits.allowance(used, schema_bytes, output, true)
    }

    // Debit a full generation before dispatch, including retries. Only a
    // validated usage report can release the unused portion.
    fn reserve(
        &self,
        body: &mut Value,
        final_round: bool,
        length_retry: Option<LengthRetry>,
    ) -> Result<Grant, &'static str> {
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
        if micros < self.limits.per_request * (1 + reserve as u64) {
            return Err("cost_limit");
        }

        let run = self.limits.tokens.saturating_sub(state.tokens);
        // Hold back the largest synthesis before another planning turn.
        let held = if reserve > 0 {
            self.limits.synthesis_debit()
        } else {
            0
        };
        let available = run.checked_sub(held).ok_or("token_limit")?;
        let answer = final_round || !self.tools || answer_retry;
        let artifact_pending = !answer && self.artifact_next(body).is_some();
        let price_output = answer || length_retry.is_some() || artifact_pending;
        let target = match (answer, time >= FINAL_TIME) {
            (true, true) => ("final_tokens", self.limits.final_tokens.max(MAX_OUTPUT)),
            (true, false) => ("time", MAX_OUTPUT),
            (false, _) if matches!(length_retry, Some(LengthRetry::Artifact(_))) => (
                "artifact_retry",
                self.limits.final_tokens.max(ARTIFACT_RETRY_OUTPUT),
            ),
            (false, _) if length_retry.is_some() => (
                "planning_retry",
                self.limits.final_tokens.max(TRUNCATED_PLANNING_OUTPUT),
            ),
            (false, true) if artifact_pending => ("artifact_planning", ARTIFACT_OUTPUT),
            (false, _) => ("planning", MAX_OUTPUT),
        };
        // Reserve the serialized overhead of the largest possible note for this
        // request before compaction. The actual cap is filled in after pricing.
        let max_output = target.1.min(self.limits.model_output);
        body["max_tokens"] = json!(max_output);
        let cap = self.limits.phase_cap(price_output, final_round);
        let closing = state.closing.clone().filter(|_| final_round);
        let guidance = |output| {
            let ceilings = output_guidance(self.limits, output, length_retry, artifact_pending);
            match &closing {
                Some(note) => format!("{note}\n{ceilings}"),
                None => ceilings,
            }
        };
        let prompt = &body["messages"][0]["content"];
        let mut padded = prompt.clone();
        append_system(&mut padded, &guidance(max_output))?;
        let note = padded.to_string().len() - prompt.to_string().len();
        let wire_target = cap.saturating_sub(FRAMING + note);
        let room = self.limits.allowance(
            state.tokens,
            0,
            MAX_OUTPUT.min(self.limits.model_output),
            reserve > 0,
        );
        let limit = compact::Limit {
            bytes: wire_target.min(room.bytes.saturating_sub(note)),
            tokens: room.tokens.saturating_sub(tokens(note)),
        };
        if !answer_retry {
            crate::recall::fit(
                body,
                limit
                    .bytes
                    .min(limit.tokens.saturating_mul(BYTES_PER_TOKEN)),
            );
            compact::request(body, limit);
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
        if reserve > 0 && !answer_retry {
            let reads = calls.min(self.limits.reads - state.ledger.provider_reads);
            let local = calls.min(self.limits.local - state.ledger.local_calls);
            let report = format!(
                "Remaining budget: {calls} tool calls ({reads} reads, {local} local), {left} model requests including this one, {} s, {run} tokens, {micros} micro-USD. Never repeat identical calls.",
                time.as_secs(),
            );
            append_system(&mut body["messages"][0]["content"], &report)?;
            compact::request(body, limit);
            if body.to_string().len() > wire_target {
                trim_system(body, wire_target);
                if body.to_string().len() > wire_target {
                    return Err("context_limit");
                }
            }
        }
        let estimated = body.to_string().len().saturating_add(FRAMING + note);
        let (output, binding) = self
            .limits
            .output(estimated, available, target, price_output)?;
        if matches!(length_retry, Some(LengthRetry::Planning(previous) | LengthRetry::Artifact(previous)) if output <= previous)
        {
            return Err("no_larger_output_cap");
        }
        body["max_tokens"] = json!(output);
        append_system(&mut body["messages"][0]["content"], &guidance(output))?;
        let input = body.to_string().len().saturating_add(FRAMING);
        debug_assert!(input <= estimated);
        let debit = self.limits.debit(tokens(input), output);
        // `bytes` is the serialized estimate with framing, never a token count.
        tracing::info!(
            event = "model.output",
            limit = binding,
            bytes = input,
            output,
            "request envelope"
        );
        body["max_tokens"] = json!(output);
        state.tokens = state.tokens.saturating_add(debit);
        state.requests += 1;
        state.spent_micros = state.spent_micros.saturating_add(self.limits.per_request);
        Ok(Grant {
            left: left - 1,
            input,
            output,
            debit,
            binding,
        })
    }

    /// A review uses the parent generation ledger and has no path through
    /// history attachment, Rig tool dispatch, repairs, retries, or fallback.
    pub(crate) async fn review_exchange<F, M>(
        &self,
        mut body: Value,
        window: (Option<usize>, Option<u64>),
        send: &F,
    ) -> Result<String, Failure>
    where
        F: Fn(Value) -> M,
        M: Future<Output = Result<Value, Failure>>,
    {
        const OUTPUT: u64 = 900;
        const INPUT_BYTES: usize = 12 * 1024;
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
                    .tokens
                    .saturating_add(debit)
                    .saturating_add(self.limits.synthesis_debit())
                    > self.limits.tokens
                || state
                    .spent_micros
                    .saturating_add(self.limits.per_request.saturating_mul(2))
                    > self.limits.micros
                || (input as u64)
                    .saturating_mul(PROMPT_USD_PER_MILLION)
                    .saturating_add(output.saturating_mul(OUTPUT_USD_PER_MILLION))
                    > self.limits.per_request
            {
                return Err(Failure::Model);
            }
            state.requests += 1;
            state.tokens += debit;
            state.spent_micros += self.limits.per_request;
        }
        self.stats.request();
        let reply = timeout_at(end, send(body.clone()))
            .await
            .unwrap_or(Err(Failure::Stopped(cause)))?;
        let usage = &reply["usage"];
        let total = reported_tokens(usage) as usize;
        let cost = (usage["cost"].as_f64().unwrap_or_default() * 1_000_000.0).ceil() as u64;
        let mut state = self.state.lock().unwrap();
        // Malformed replies may still carry real usage. Keep their entire
        // up-front reservation and account for any provider overage.
        state.tokens = state.tokens.saturating_add(total.saturating_sub(debit));
        state.spent_micros = state
            .spent_micros
            .saturating_add(cost.saturating_sub(self.limits.per_request));
        let actual =
            validate_capped(&reply, &body, self.limits.per_request).map_err(|_| Failure::Model)?;
        let used = self
            .limits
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
            .filter(|s| s.len() <= 6_000)
            .ok_or(Failure::Model)?;
        state.tokens = state.tokens.saturating_sub(debit.saturating_sub(used));
        state.spent_micros = state
            .spent_micros
            .saturating_sub(self.limits.per_request.saturating_sub(actual));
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
        let targets = self.targets();
        let answer = final_round || !self.tools;
        let cap = self
            .limits
            .phase_cap(answer, final_round)
            .saturating_sub(FRAMING);
        if let Some(rates) = self.limits.price_nanos {
            // Bind the cached quote to exactly the model the budget resolved.
            // Do not discount a provider/model fallback.
            if body["model"].as_str() != Some(model.as_ref()) || !body["models"].is_null() {
                return Err(Failure::Model);
            }
            route_prices(&mut body, rates);
        }
        // A closing request already carries the run's memory and history.
        let attached_memory = if final_round {
            let mut state = self.state.lock().unwrap();
            state.last.take().and_then(|last| last.memory)
        } else if let Some(scope) = &self.recall {
            if body.to_string().len() > cap
                && let Some(tools) = body["tools"].as_array_mut()
            {
                tools.retain(|t| {
                    !t["function"]["name"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("memory_"))
                });
            }
            crate::recall::attach(
                &scope.0,
                &scope.1,
                &mut body,
                cap,
                crate::recall::Targets::bytes(targets.memory),
            )
            .await
            .map(Arc::new)
        } else {
            None
        };
        if !final_round && let (Some(initial), Some(scope)) = (&self.history, &self.recall) {
            initial.attach_with(
                &scope.1,
                &mut body,
                cap,
                false,
                Some(targets.history),
                Some(self.window()),
            );
        }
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
        let mut artifact_next = (!final_round).then(|| self.artifact_next(&body)).flatten();
        loop {
            let mut request = body.clone();
            let answer_retry = matches!(length_retry, Some(LengthRetry::Answer(_)));
            if answer_retry || final_round {
                forbid_tools(&mut request, self.limits.tool_choice);
            }
            if matches!(length_retry, Some(LengthRetry::Artifact(_))) {
                let Some(step) = artifact_next else {
                    return Err(Failure::Model);
                };
                request["tool_choice"] = step.selected().map_or_else(
                    || json!("required"),
                    |name| json!({"type":"function","function":{"name":name}}),
                );
            }
            let phase = length_retry
                .map(LengthRetry::phase)
                .unwrap_or(if final_round {
                    "synthesis"
                } else if artifact_next.is_some() {
                    "artifact_planning"
                } else if self.tools {
                    "planning"
                } else {
                    "answer"
                });
            let reserved = self.reserve(&mut request, final_round, length_retry);
            // A local limit ends tool use, not the conversation: Rig's last
            // turn answers from everything it already holds.
            if let Err(
                reason @ ("call_limit" | "request_limit" | "token_limit" | "cost_limit"
                | "context_limit"),
            ) = reserved
                && self.tools
                && !final_round
                && length_retry.is_none()
                && !retrying_timeout
            {
                self.close(reason);
                final_round = true;
                offered.clear();
                artifact_next = None;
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
            let reply = timeout_at(
                end,
                CHAT_ATTEMPT_TIMEOUT.scope(attempt_timeout, send(request.clone())),
            )
            .await
            .unwrap_or(Err(Failure::Stopped(cause)));
            retrying_timeout = false;
            // Even an error or malformed reply can report a larger bill.
            if let Ok(data) = &reply {
                let usage = &data["usage"];
                let tokens = reported_tokens(usage);
                let cost = (usage["cost"].as_f64().unwrap_or_default() * 1_000_000.0).ceil() as u64;
                let mut state = self.state.lock().unwrap();
                state.tokens = state
                    .tokens
                    .saturating_add((tokens as usize).saturating_sub(grant.debit));
                state.spent_micros = state
                    .spent_micros
                    .saturating_add(cost.saturating_sub(self.limits.per_request));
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
                    self.limits.per_request,
                    self.limits.rates(),
                )
                .and_then(|cost| {
                    let mut state = self.state.lock().unwrap();
                    let used = self.limits.check_usage(&data, grant.input, grant.output)?;
                    state.tokens = state
                        .tokens
                        .saturating_sub(grant.debit.saturating_sub(used));
                    state.spent_micros = state
                        .spent_micros
                        .saturating_sub(self.limits.per_request.saturating_sub(cost));
                    if matches!(length_retry, Some(LengthRetry::Artifact(_))) {
                        let calls = &data["choices"][0]["message"]["tool_calls"];
                        let required =
                            artifact_next.ok_or_else(|| refuse("artifact_retry_tool_required"))?;
                        if !calls.as_array().is_some_and(|calls| {
                            calls.len() == 1
                                && calls[0]["function"]["name"]
                                    .as_str()
                                    .is_some_and(|name| required.accepts(name))
                        }) {
                            return Err(refuse("artifact_retry_tool_required"));
                        }
                    }
                    let Some(batch) = data["choices"][0]["message"]["tool_calls"]
                        .as_array_mut()
                        .filter(|b| !b.is_empty())
                    else {
                        return Ok(repair::Decision::Dispatch);
                    };
                    if final_round || answer_retry {
                        return Err(refuse("tools_not_offered"));
                    }
                    let decision = state.ledger.prepare(batch, &offered, check, self.limits)?;
                    state.batches += 1;
                    if matches!(decision, repair::Decision::Refuse(_)) {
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
                        stats.invalid();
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
                            let artifact_retry = artifact_next.is_some();
                            // Once an artifact tool ran, a retry keeps the tools:
                            // a tool-free regeneration cannot finish the visual.
                            let text_answer = !artifact_retry
                                && !artifact_called(&body)
                                && (calls.is_null() || calls.as_array().is_some_and(Vec::is_empty));
                            let kind = if artifact_retry {
                                LengthRetry::Artifact(grant.output)
                            } else if text_answer {
                                LengthRetry::Answer(grant.output)
                            } else {
                                LengthRetry::Planning(grant.output)
                            };
                            let mut state = self.state.lock().unwrap();
                            let used = if text_answer {
                                &mut state.answer_retry_used
                            } else {
                                &mut state.planning_retry_used
                            };
                            let guard = if final_round {
                                Some("synthesis")
                            } else if *used || answer_retry {
                                Some("already_retried")
                            } else if !text_answer && !self.tools {
                                Some("tools_disabled")
                            } else if grant.left <= usize::from(self.tools && !text_answer) {
                                Some("request_reserve")
                            } else if !text_answer && self.limits.model_output <= grant.output {
                                Some("model_output_cap")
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
                                *used = true;
                                length_retry = Some(kind);
                                attempt += 1;
                                continue;
                            }
                        }
                        let terminal = if answer_retry && r.reason == "tools_not_offered" {
                            // A regeneration without tools still asked for one:
                            // the work was too large to finish, not a wrong app.
                            let stop = if self.visual_run() || artifact_called(&body) {
                                "visual_unfinished"
                            } else {
                                "answer_unfinished"
                            };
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
                            let stop = if r.tool.as_deref().is_some_and(agent::memory_write_tool) {
                                "memory_arguments"
                            } else {
                                "repair_limit"
                            };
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
                Failure::Temporary(t) => (t, crate::diag::Class::Unavailable.label()),
                Failure::Stopped(Gap::ProviderTimeout) => {
                    retrying_timeout = true;
                    (retry::Temporary(Duration::ZERO), "provider_timeout")
                }
                _ => return Err(err),
            };
            if final_round
                || answer_retry
                || matches!(length_retry, Some(LengthRetry::Artifact(_)))
                || grant.left <= usize::from(self.tools)
            {
                if !final_round && self.tools && !retrying_timeout {
                    self.stop("request_limit");
                }
                return Err(err);
            }
            let wait = retry::wait("openrouter.chat", attempt, delay, reason);
            let (end, cause) = self.attempt_deadline(false);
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
            add_late(&mut last.body, late, self.limits.phase_cap(true, true) / 3);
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
    let mut note = if gap == "memory_arguments" {
        "The optional MEMORY.md change could not be validated and no rejected call ran. Answer the user's substantive request from the question, the conversation and general knowledge where appropriate. Do not invent external facts or completed actions. Do not claim that you changed memory. Hoot will disclose that separately. If the user only requested a memory change, do not pretend it happened.".to_owned()
    } else {
        let shown = if matches!(gap, "token_limit" | "token_budget" | "deadline") {
            "Hoot displays this reason separately. Omit budget commentary."
        } else {
            "State that reason accurately."
        };
        format!(
            "Host stop reason ({gap}): {} {shown} This is the final turn: answer in plain language from the conversation and its tool results. Call no tools and emit no tool-call markup. Never infer tool availability or remaining counts from this turn. Never say a completed lookup did not run. Failed operations: {failed_reads:?}. Explain material gaps alongside the affected finding. Never infer an outage. State what could not be verified and flag truncated results. If there are no results, say so. Do not suggest model setup for local limits. Never claim a draft was applied.",
            stop_reason(gap)
        )
    };
    if ran {
        note.push_str(" Tools already ran in this run. Never say that no tool or search ran or that none were available.");
    }
    note
}

/// A request with only the question, for a run that never sent one.
fn opening(model: &str, question: &str) -> Value {
    let mut body = routing();
    body["model"] = json!(model);
    body["messages"] = json!([
        {"role":"system","content":INSTRUCTIONS},
        {"role":"user","content":question}
    ]);
    body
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
    let limits = crate::limits::Policy::default().resolve("deep dive");
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let mut body = json!({"messages":[{"role":"system","content":"test"},{"role":"user","content":"⏱".repeat(170000)}]});
    budget.reserve(&mut body, false, None).unwrap();
    assert!((500_000..=524_288).contains(&body.to_string().len()));
    body["messages"][1]["content"] = json!("⏱".repeat(180000));
    assert_eq!(budget.reserve(&mut body, false, None), Err("context_limit"));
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

#[cfg(test)]
fn policy(pairs: &[(&str, &str)]) -> crate::limits::Policy {
    crate::limits::Policy::load(|k| {
        pairs
            .iter()
            .find(|(name, _)| *name == k)
            .map(|(_, v)| (*v).into())
    })
    .unwrap()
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
async fn only_final_requests_can_spend_the_deep_output_allowance() {
    let deep = crate::limits::Policy::default().resolve("deep dive");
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
    assert_eq!(sent(deep, true, false, 90).await, 1800);
    assert_eq!(sent(deep, true, true, 90).await, 5000);
    assert_eq!(sent(deep, false, false, 90).await, 5000);
    assert_eq!(sent(deep, true, true, 8).await, 1800);
    // A narrow model output ceiling wins over the profile.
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
    let quick = crate::limits::Policy::default().resolve("hello");
    assert_eq!(sent(quick, true, true, 90).await, 1800);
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

// The run 594e20eb shape: a tools-disabled answer with a near-65k serialized
// estimate and an 8,000-token profile. `binding` names the limiting term;
// `input` is the byte estimate, `prompt_tokens` the provider-reported count.
#[tokio::test]
async fn near_65k_answers_keep_the_profile_output_within_every_limit() {
    let limits = |micros: &'static str| {
        policy(&[
            ("HOOT_EFFORT_DEEP", "50,480,524288,8000"),
            ("HOOT_REQUEST_MICRO_USD", micros),
            ("HOOT_RUN_MICRO_USD", "36720000"),
        ])
        .resolve("deep dive")
    };
    let body = json!({"messages":[{"role":"system","content":"test"},
        {"role":"user","content":"x".repeat(65_700)}]});
    let budget = |l: Limits| Budget::new(l, Instant::now() + l.duration, false, Arc::default());
    let usage = json!({"prompt_tokens":65_891,"completion_tokens":10,"cost":0.01});

    // Adequate cost: the wire request keeps 8,000 and the old 65,891-token
    // rejection now fits because every configured limit allows it.
    let b = budget(limits("3600000"));
    let grant = b.reserve(&mut body.clone(), false, None).unwrap();
    assert!(grant.input > 65_536);
    assert_eq!((grant.output, grant.binding), (8000, "final_tokens"));
    b.state.lock().unwrap().requests = 0;
    let (sent, result) = wire(&b, body.clone(), false, usage.clone(), "stop").await;
    assert_eq!(sent.unwrap()["max_tokens"], 8000);
    assert!(result.is_ok());

    // Lower affordability shrinks output to what worst-case prices allow.
    let l = limits("1500000");
    let grant = budget(l).reserve(&mut body.clone(), false, None).unwrap();
    assert_eq!(grant.binding, "cost");
    assert!((1800..8000).contains(&grant.output));
    let worst = grant.input as u64 * PROMPT_USD_PER_MILLION + grant.output * OUTPUT_USD_PER_MILLION;
    assert!(worst <= l.per_request);

    // Lowest affordability stops before transmission rather than overspend.
    let (sent, result) = wire(
        &budget(limits("720000")),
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
        ..limits("3600000")
    };
    assert_eq!(
        budget(small).reserve(&mut body.clone(), false, None),
        Err("context_limit")
    );
    let data = json!({"usage":usage});
    assert!(small.usage(&data, &body).is_err());
    assert!(limits("3600000").usage(&data, &body).is_ok());

    // A length finish is a rejection, never a successful answer.
    let (_, result) = wire(&budget(limits("3600000")), body, false, usage, "length").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn unaffordable_requests_never_reach_the_provider_and_restores_keep_spend() {
    let quick = crate::limits::Policy::default().resolve("hello");
    let body =
        json!({"messages":[{"role":"system","content":"test"},{"role":"user","content":"q"}]});
    let usage = json!({"prompt_tokens":10,"completion_tokens":10,"cost":0.001});
    let poor = Limits {
        micros: quick.per_request - 1,
        ..quick
    };
    let budget = Budget::new(poor, Instant::now() + quick.duration, true, Arc::default());
    let (sent, result) = wire(&budget, body.clone(), true, usage, "stop").await;
    assert!(sent.is_none() && result.is_err());

    // A checkpoint carries spent cost and tokens into the restarted run.
    let two = Limits {
        micros: 2 * quick.per_request,
        ..quick
    };
    let first = Budget::new(two, Instant::now() + quick.duration, true, Arc::default());
    first.reserve(&mut body.clone(), true, None).unwrap();
    let mut restarted = Budget::new(two, Instant::now() + quick.duration, true, Arc::default());
    restarted.restore(first.snapshot().unwrap()).unwrap();
    let (old, new) = (first.state.lock().unwrap(), restarted.state.lock().unwrap());
    assert_eq!(
        (old.spent_micros, old.tokens),
        (new.spent_micros, new.tokens)
    );
    drop((old, new));
    // The remaining allowance no longer covers a turn plus synthesis.
    assert_eq!(
        restarted.reserve(&mut body.clone(), false, None),
        Err("cost_limit")
    );
}

#[test]
fn exported_allowance_shrinks_with_overhead_and_never_underflows() {
    let quick = crate::limits::Policy::default().resolve("hello");
    let budget = Budget::new(quick, Instant::now() + quick.duration, true, Arc::default());
    let base = budget.allowance(0, MAX_OUTPUT);
    let schema = budget.allowance(4096, MAX_OUTPUT);
    assert!(schema.bytes < base.bytes && schema.tokens < base.tokens);
    // Output costs tokens; bytes shrink only once the model window binds.
    let longer = budget.allowance(0, 8000);
    assert!(longer.tokens < base.tokens && longer.bytes == base.bytes);
    let window = Limits {
        context: quick.cap() / BYTES_PER_TOKEN + 4096,
        ..quick
    };
    let narrow = Budget::new(
        window,
        Instant::now() + quick.duration,
        true,
        Arc::default(),
    );
    assert!(narrow.allowance(0, 8000).bytes < narrow.allowance(0, MAX_OUTPUT).bytes);
    let held = quick.synthesis_debit();
    assert_eq!(
        base.tokens,
        quick.tokens - held - FRAMING - MAX_OUTPUT as usize
    );
    assert_eq!(base.bytes, quick.cap() - FRAMING);
    assert_eq!(
        budget.allowance(usize::MAX, u64::MAX),
        Allowance {
            bytes: 0,
            tokens: 0
        }
    );
    // The token allowance is reported in tokens and also ends at zero once
    // the run reserve is spent, independent of the byte ceiling.
    budget.state.lock().unwrap().tokens = quick.tokens - held;
    assert_eq!(budget.allowance(0, MAX_OUTPUT).tokens, 0);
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

// Run 594e20eb grew 3–9k tokens per round. Eleven ~9 kB rounds stay far
// below the byte ceiling, yet must shrink once the run's tokens bind.
#[tokio::test]
async fn token_pressure_below_the_byte_ceiling_compacts_before_transmission() {
    let limits = Limits {
        calls: 20,
        reads: 20,
        attempts: 30,
        ..crate::limits::Policy::default().resolve("quick")
    };
    let body = compact::rounds(11, 3000);
    let size = body.to_string().len();
    assert!((90_000..limits.cap() - 64_000).contains(&size));
    let usage = json!({"prompt_tokens":100,"completion_tokens":10,"cost":0.001});

    // Fitting both bounds passes through with only the counters appended.
    let budget = replayed(limits, &body);
    let (sent, result) = wire(&budget, body.clone(), false, usage.clone(), "stop").await;
    assert!(result.is_ok());
    let sent = sent.unwrap();
    assert_eq!(
        sent["messages"].as_array().unwrap()[1..],
        body["messages"].as_array().unwrap()[1..]
    );

    // The run has spent enough that only ~20k tokens remain for input.
    let budget = replayed(limits, &body);
    let spent = limits.tokens - limits.synthesis_debit() - 20_000;
    budget.state.lock().unwrap().tokens = spent;
    let room = budget.allowance(0, MAX_OUTPUT).tokens * BYTES_PER_TOKEN;
    let (sent, result) = wire(&budget, body.clone(), false, usage.clone(), "stop").await;
    assert!(result.is_ok());
    let sent = sent.unwrap();
    assert!(sent.to_string().len() <= room && room < size);
    assert_eq!(sent["messages"].as_array().unwrap().len(), 24);
    assert_eq!(sent["messages"][23], body["messages"][23]);
    let text = sent.to_string();
    for kept in ["job-0", "src/budget.rs:311", "2 of 3 shards", "[truncated]"] {
        assert!(text.contains(kept), "{kept}");
    }
    // When compaction cannot fit, the turn closes the run instead, within
    // the room held back for it.
    let budget = replayed(limits, &body);
    budget.state.lock().unwrap().tokens = limits.tokens - limits.synthesis_debit() - 2_000;
    let (sent, result) = wire(&budget, body.clone(), false, usage, "stop").await;
    assert!(result.is_ok());
    let sent = sent.unwrap();
    assert!(tools_off(&sent) && sent.to_string().len() <= limits.phase_cap(true, true));
    let state = budget.state.lock().unwrap();
    assert_eq!((state.requests, state.gap), (1, Some("token_limit")));
}

#[tokio::test]
async fn resumed_runs_cannot_replay_writes_and_revoked_evidence_is_never_summarized() {
    let quick = crate::limits::Policy::default().resolve("quick");
    let first = Budget::new(quick, Instant::now() + quick.duration, true, Arc::default());
    let write = |id: &str| {
        vec![json!({"id":id,"type":"function","function":{"name":"write","arguments":"{}"}})]
    };
    let stage = |_: &str, _: &str| Some(agent::Effect::Stage);
    let prepare = |budget: &Budget, id| {
        budget
            .state
            .lock()
            .unwrap()
            .ledger
            .prepare(&mut write(id), &["write"], &stage, quick)
            .map(|_| ())
            .map_err(|r| r.reason)
    };
    // A mockup may be staged twice in one run: the first version and one
    // correction. A resumed run inherits the count and gets no third.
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
async fn independent_review_debits_parent_ledger_and_reserves_final_generation() {
    let mut limits = crate::limits::Policy::default().resolve("quick");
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
            .review_exchange(request.clone(), (None, None), &send)
            .await
            .unwrap(),
        "review"
    );
    assert_eq!(
        budget.review_exchange(request, (None, None), &send).await,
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
async fn independent_review_rejects_tool_responses_and_model_substitution() {
    let limits = crate::limits::Policy::default().resolve("quick");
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
                .review_exchange(request.clone(), (None, None), &|_| std::future::ready(Ok(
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

    let limits = crate::limits::Policy::default().resolve("quick");
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let native = native_evidence(Some(json!({
        "text": ["Verified public fixture", "🦉".repeat(3000)]
    })));
    budget.record("mcp_native_web_search_exa_example", native.render());
    budget.record(
        "mcp_native_web_fetch_example",
        native_evidence(None).render(),
    );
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
    assert!(visible.contains("Failed operations: [\"mcp_native_web_fetch_example\"]"));
    assert!(!visible.contains("This is not provider evidence."));
    assert!(answer.contains("Completed checks (1)"));
    assert!(!answer.contains("couldn't verify any new results"));
}

#[test]
fn answer_output_limits_report_the_live_cost_cap_without_modifying_tool_evidence() {
    let mut limits = crate::limits::Policy::default().resolve("deep dive");
    limits.model_output = 3900;
    limits.per_request = 320_000;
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
        .reserve(&mut request, false, Some(LengthRetry::Answer(1800)))
        .unwrap();
    assert_eq!(grant.binding, "cost");
    assert!((1800..3900).contains(&grant.output));
    assert_eq!(request["max_tokens"], grant.output);
    assert_eq!(request["messages"].as_array().unwrap()[1..], original);
    let system = request["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("final answer 3900 tokens"));
    assert!(system.contains(&format!("This response: at most {} tokens", grant.output)));
    assert!(
        grant.input as u64 * PROMPT_USD_PER_MILLION + grant.output * OUTPUT_USD_PER_MILLION
            <= limits.per_request
    );
}

#[tokio::test]
async fn exact_catalog_price_allows_large_context_with_bounded_router_and_missing_cost() {
    let mut limits = crate::limits::Policy::default().resolve("deep dive");
    limits.final_tokens = 8000;
    limits.price_nanos = Some([100, 400]);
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
    assert_eq!(sent["max_tokens"], 8000);
    assert_eq!(
        sent["provider"]["max_price"],
        json!({
            "prompt":"0.100","completion":"0.400","request":"0"
        })
    );
    assert_eq!(sent["provider"]["allow_fallbacks"], false);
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

#[test]
fn synthesis_bound_scales_with_request_budget_and_token_reserve() {
    let mut limits = crate::limits::Policy::default().resolve("deep dive");
    let default = limits.phase_cap(true, true);
    limits.per_request = 3_600_000;
    assert!(limits.phase_cap(true, true) > default * 5);
    limits.tokens = 100_000;
    assert!(limits.minimum_run_tokens() <= limits.tokens);
    limits.price_nanos = Some([100, 400]);
    assert!(limits.synthesis_debit() <= limits.tokens / 2);
}

#[tokio::test]
async fn visual_artifact_length_retry_keeps_tools_and_accepts_valid_html_dispatch() {
    let mut limits = crate::limits::Policy::default().resolve("deep dive");
    limits.per_request = 3_600_000;
    limits.micros = limits.per_request * 3;
    let mut budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.artifact_requested = crate::visuals::requested("Build a mockup of the dashboard");
    let body = json!({
        "model":"provider/test",
        "messages":[{"role":"system","content":"test"},{"role":"user","content":"Build a mockup of the dashboard"}],
        "tools":[{"type":"function","function":{"name":ARTIFACT_CREATE}},
                 {"type":"function","function":{"name":ARTIFACT_RENDER}}]
    });
    let replies = [
        json!({"usage":{"prompt_tokens":50,"completion_tokens":4000,"cost":0.01},
               "choices":[{"finish_reason":"length","message":{"role":"assistant","content":"UNFINISHED_MOCK_HTML"}}]}),
        json!({"usage":{"prompt_tokens":60,"completion_tokens":4200,"cost":0.01},
        "choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
            {"id":"create-1","type":"function","function":{"name":ARTIFACT_CREATE,
             "arguments":r#"{"html":"<div><h1>Build overview</h1></div>"}"#}}
        ]}}]}),
    ];
    let sent = Mutex::new(Vec::new());
    let checked = Mutex::new(0);
    let send = |value| {
        let mut requests = sent.lock().unwrap();
        let reply = replies[requests.len()].clone();
        requests.push(value);
        std::future::ready(Ok(reply))
    };
    let reply = budget
        .exchange(
            body,
            "provider/test".into(),
            &send,
            &|name, raw| {
                *checked.lock().unwrap() += 1;
                (name == ARTIFACT_CREATE && agent::valid_arguments(name, raw))
                    .then_some(agent::Effect::Stage)
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        reply["choices"][0]["message"]["tool_calls"][0]["id"],
        "create-1"
    );
    assert_eq!(*checked.lock().unwrap(), 1);
    let requests = sent.into_inner().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["max_tokens"], 4000);
    assert_eq!(requests[1]["max_tokens"], 8000);
    assert_eq!(requests[0]["tools"], requests[1]["tools"]);
    assert_eq!(
        requests[1]["tool_choice"]["function"]["name"],
        ARTIFACT_CREATE
    );
    assert!(!requests[1].to_string().contains("UNFINISHED_MOCK_HTML"));
    assert!(
        requests[1]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("previous generation was cut off and discarded")
    );
}

#[tokio::test]
async fn long_answer_retry_timeout_is_scoped_and_clamps_to_run_deadline() {
    let mut limits = crate::limits::Policy::default().resolve("deep dive");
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
        budget.attempt_timeout(Some(LengthRetry::Artifact(4000)), 8000),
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

#[test]
fn visual_artifact_retry_never_bypasses_an_offered_revision_step() {
    let limits = crate::limits::Policy::default().resolve("deep dive");
    let mut budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    budget.artifact_requested = true;
    let mut body = json!({
        "tools":[{"function":{"name":ARTIFACT_CREATE}},
                 {"function":{"name":ARTIFACT_RENDER}},
                 {"function":{"name":ARTIFACT_REVISE}}]
    });
    let pending = budget.artifact_next(&body).unwrap();
    assert_eq!(pending, ArtifactStep::ReviseOrCreate);
    assert!(pending.accepts(ARTIFACT_CREATE) && pending.accepts(ARTIFACT_REVISE));
    assert!(!pending.accepts("unrelated_write") && !pending.accepts(ARTIFACT_RENDER));
    body["tool_choice"] = json!({"type":"function","function":{"name":ARTIFACT_REVISE}});
    assert_eq!(budget.artifact_next(&body), Some(ArtifactStep::Revise));
    body["tool_choice"] = json!("auto");
    body["messages"] =
        json!([{"role":"assistant","tool_calls":[{"function":{"name":ARTIFACT_REVISE}}]}]);
    assert_eq!(budget.artifact_next(&body), Some(ArtifactStep::Create));
    body["messages"] =
        json!([{"role":"assistant","tool_calls":[{"function":{"name":ARTIFACT_CREATE}}]}]);
    assert_eq!(budget.artifact_next(&body), Some(ArtifactStep::Render));
}

#[cfg(test)]
fn revision_body() -> Value {
    json!({
        "model":"provider/test",
        "messages":[{"role":"system","content":"test"},
                    {"role":"user","content":"Change the mockup header to blue"},
                    {"role":"assistant","tool_calls":[{"id":"revise-1","type":"function",
                        "function":{"name":ARTIFACT_REVISE,"arguments":"{}"}}]},
                    {"role":"tool","tool_call_id":"revise-1","content":"{\"found\":true}"}],
        "tools":[{"type":"function","function":{"name":ARTIFACT_CREATE}},
                 {"type":"function","function":{"name":ARTIFACT_RENDER}},
                 {"type":"function","function":{"name":ARTIFACT_REVISE}}]
    })
}

#[tokio::test]
async fn a_revision_without_a_visual_request_keeps_the_artifact_retry() {
    // A thread reply opened the stored mock, but the run was not marked as a
    // visual request. The clipped page retries with the artifact tool, never
    // as a tool-free answer.
    let mut limits = crate::limits::Policy::default().resolve("deep dive");
    limits.per_request = 3_600_000;
    limits.micros = limits.per_request * 4;
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    assert!(!budget.artifact_requested);
    let usage = |output| json!({"prompt_tokens":50,"completion_tokens":output,"cost":0.01});
    let revise = json!({"role":"assistant","tool_calls":[{"id":"revise-1","type":"function",
        "function":{"name":ARTIFACT_REVISE,"arguments":"{}"}}]});
    let replies = [
        json!({"usage":usage(20),"choices":[{"finish_reason":"tool_calls","message":revise.clone()}]}),
        json!({"usage":usage(4000),
               "choices":[{"finish_reason":"length","message":{"role":"assistant","content":"UNFINISHED_MOCK_HTML"}}]}),
        json!({"usage":usage(4200),
        "choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
            {"id":"create-1","type":"function","function":{"name":ARTIFACT_CREATE,
             "arguments":r#"{"html":"<div><h1>Build overview</h1></div>"}"#}}
        ]}}]}),
    ];
    let sent = Mutex::new(Vec::new());
    let send = |value| {
        let mut requests = sent.lock().unwrap();
        let reply = replies[requests.len()].clone();
        requests.push(value);
        std::future::ready(Ok(reply))
    };
    let check = |name: &str, raw: &str| match name {
        ARTIFACT_REVISE => Some(agent::Effect::BoundedLocal(1)),
        ARTIFACT_CREATE if agent::valid_arguments(name, raw) => Some(agent::Effect::Stage),
        _ => None,
    };
    let mut body = revision_body();
    body["messages"].as_array_mut().unwrap().truncate(2);
    let first = budget
        .exchange(body.clone(), "provider/test".into(), &send, &check, false)
        .await
        .unwrap();
    let messages = body["messages"].as_array_mut().unwrap();
    messages.push(first["choices"][0]["message"].clone());
    messages.push(json!({"role":"tool","tool_call_id":"revise-1","content":"{\"found\":true}"}));
    let reply = budget
        .exchange(body, "provider/test".into(), &send, &check, false)
        .await
        .unwrap();
    assert_eq!(
        reply["choices"][0]["message"]["tool_calls"][0]["id"],
        "create-1"
    );
    let requests = sent.into_inner().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1]["max_tokens"], 4000);
    assert_eq!(requests[2]["max_tokens"], 8000);
    assert_eq!(requests[1]["tools"], requests[2]["tools"]);
    assert_eq!(
        requests[2]["tool_choice"]["function"]["name"],
        ARTIFACT_CREATE
    );
}

#[test]
fn an_opened_stored_visual_marks_the_run_visual() {
    let limits = crate::limits::Policy::default().resolve("deep dive");
    let mut budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    let notes = Arc::new(Mutex::new(agent::Notes::default()));
    budget.visual = Some(notes.clone());
    let body = json!({"tools":[{"function":{"name":ARTIFACT_CREATE}},
                               {"function":{"name":ARTIFACT_RENDER}},
                               {"function":{"name":ARTIFACT_REVISE}}]});
    // Offering artifact_revise alone, as every tool run does, is not a visual run.
    assert_eq!(budget.artifact_next(&body), None);
    notes.lock().unwrap().revises = Some(uuid::Uuid::new_v4());
    assert_eq!(
        budget.artifact_next(&body),
        Some(ArtifactStep::ReviseOrCreate)
    );
    assert!(artifact_called(&revision_body()));
    assert!(!artifact_called(&body));
}

#[tokio::test]
async fn a_tool_call_in_a_tool_free_regeneration_explains_the_size() {
    let mut limits = crate::limits::Policy::default().resolve("deep dive");
    limits.per_request = 3_600_000;
    limits.micros = limits.per_request * 4;
    for visual in [false, true] {
        let mut budget = Budget::new(
            limits,
            Instant::now() + limits.duration,
            true,
            Arc::default(),
        );
        if visual {
            let notes = Arc::new(Mutex::new(agent::Notes::default()));
            notes.lock().unwrap().revises = Some(uuid::Uuid::new_v4());
            budget.visual = Some(notes);
        }
        // No artifact tools are offered, so a clipped text reply regenerates
        // without tools, and the model still answers with a tool call.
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
        let expected = if visual {
            Gap::VisualUnfinished
        } else {
            Gap::Unfinished
        };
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
    let quick = crate::limits::Policy::default().resolve("quick");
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
    let mut limits = crate::limits::Policy::default().resolve("quick");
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
    assert_eq!(*sent.lock().unwrap(), 1);
}

#[tokio::test]
async fn synthesis_tool_markup_is_replaced_by_a_plain_result() {
    let limits = crate::limits::Policy::default().resolve("quick");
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
    let limits = crate::limits::Policy::default().resolve("quick");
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
async fn tokens_above_the_estimate_are_charged_and_money_stays_worst_case() {
    let limits = crate::limits::Policy::default().resolve("quick");
    let budget = Budget::new(
        limits,
        Instant::now() + limits.duration,
        true,
        Arc::default(),
    );
    // Dense text: far above two bytes per token, below one token per byte.
    let body = json!({"messages":[{"role":"system","content":"test"},
        {"role":"user","content":"7".repeat(10_000)}]});
    let usage = json!({"prompt_tokens":9_000,"completion_tokens":10,"cost":0.001});
    let grant = budget.reserve(&mut body.clone(), false, None).unwrap();
    assert!(grant.debit < 9_000 && grant.input > 10_000);
    let before = budget.state.lock().unwrap().tokens;
    let (_, result) = wire(&budget, body, false, usage, "stop").await;
    assert!(result.is_ok());
    assert_eq!(budget.state.lock().unwrap().tokens - before, 9_010);
    // The cost bound still assumes one token per byte.
    let affordable = (limits.per_request * 1000 - MAX_OUTPUT * OUTPUT_USD_PER_MILLION * 1000)
        / (PROMPT_USD_PER_MILLION * 1000);
    assert_eq!(limits.phase_cap(true, false) as u64, affordable);
}
