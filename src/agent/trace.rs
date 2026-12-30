//! Allowlisted events for one Rig run: which tools were offered, every model
//! round, each dispatched tool call and the final outcome. Tool names here
//! are registered names, never raw model text. Tool output is only counted.
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use super::*;
use crate::diag::{Shape, ms};

#[derive(Default, serde::Serialize)]
pub(crate) struct Transcript {
    tools: Vec<ToolEvent>,
    error: Option<&'static str>,
}

#[derive(serde::Serialize)]
struct ToolEvent {
    tool: String,
    outcome: &'static str,
    error: Option<&'static str>,
}

impl Stats {
    pub(crate) fn record_tool(
        &self,
        name: &str,
        outcome: &'static str,
        error: Option<&'static str>,
    ) {
        if matches!(outcome, "skipped" | "rejected")
            && error.is_some_and(|e| {
                matches!(e, "invalid_arguments" | "invalid_call" | "disallowed_tool")
            })
        {
            self.metrics.failure(name, "refused", None);
        }
        if let Some(trace) = &self.transcript {
            trace.lock().unwrap().tools.push(ToolEvent {
                tool: name.to_owned(),
                outcome,
                error,
            });
        }
    }
}

/// Counters shared by the transport, the hook and the run summary.
#[derive(Default)]
pub(crate) struct Stats {
    pub(super) metrics: crate::recall_metrics::Recorder,
    pub(super) transcript: Option<Arc<Mutex<Transcript>>>,
    offered: AtomicUsize,
    rounds: AtomicUsize,
    calls: AtomicUsize,
    /// Model requests sent, including transient retries.
    requests: AtomicUsize,
    /// Tool calls the host or Rig refused before execution.
    invalid: AtomicUsize,
    /// Accepted model replies that followed a refused call.
    corrections: AtomicUsize,
    pending: std::sync::atomic::AtomicBool,
    partial: OnceLock<&'static str>,
    /// The first rejection that ended the run, as a fixed reason.
    terminal: OnceLock<&'static str>,
}

impl Stats {
    /// Record one model round and, on the first, the offered tool names.
    pub(crate) fn round(&self, offered: &[&str]) -> usize {
        self.metrics.offer(offered);
        let turn = self.rounds.fetch_add(1, Ordering::Relaxed) + 1;
        if turn == 1 {
            self.offered.store(offered.len(), Ordering::Relaxed);
            if !offered.is_empty() {
                tracing::info!(
                    event = "agent.tools",
                    outcome = "offered",
                    count = offered.len(),
                    tools = %offered.join(","),
                    "tools offered to the model"
                );
            }
        }
        turn
    }

    /// Count one model request, retries included.
    pub(crate) fn request(&self) {
        self.requests.fetch_add(1, Ordering::Relaxed);
    }

    /// A refused tool call. The next accepted reply counts as a correction.
    pub(crate) fn invalid(&self) {
        self.invalid.fetch_add(1, Ordering::Relaxed);
        self.pending.store(true, Ordering::Relaxed);
    }

    /// An accepted model reply. Logs a correction when it follows a refused
    /// call in this run.
    pub(crate) fn accepted(&self, turn: usize) {
        if self.pending.swap(false, Ordering::Relaxed) {
            let corrections = self.corrections.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::info!(
                event = "tool.correction",
                outcome = "corrected",
                turn,
                corrections,
                invalid_calls = self.invalid.load(Ordering::Relaxed),
                "model corrected a refused tool call"
            );
        }
    }

    /// A model reply refused for `reason`, which ends the run today.
    pub(crate) fn rejected(&self, reason: &'static str) {
        let _ = self.terminal.set(reason);
    }

    pub(crate) fn partial(&self, reason: &'static str) {
        let _ = self.partial.set(reason);
    }

    /// A provider reply exceeded the request envelope. Report counts only.
    pub(crate) fn exhausted(
        &self,
        limit: &'static str,
        used: u64,
        max: u64,
        outcome: &'static str,
    ) {
        tracing::warn!(
            event = "agent.budget",
            limit,
            used,
            max,
            outcome,
            requests = self.requests.load(Ordering::Relaxed),
            tool_calls = self.calls.load(Ordering::Relaxed),
            "investigation budget reached"
        );
    }
}

/// The fixed terminal class of a refused model reply. A local limit, an
/// invalid call and an incomplete reply stay distinct from upstream errors.
pub(crate) fn terminal_class(reason: &str) -> &'static str {
    match reason {
        "token_budget" | "cost_budget" => "limit_reached",
        "invalid_arguments" | "unknown_tool" | "repeated_call" | "malformed_call"
        | "tools_not_offered" => "invalid_call",
        "truncated_reply" | "filtered_reply" | "incomplete_reply" | "invalid_text"
        | "missing_reply" | "missing_usage" | "invalid_cost" => "incomplete_reply",
        _ => "model_error",
    }
}

impl Failure {
    /// A fixed label for logs. The provider ID is trusted host data.
    pub(crate) fn label(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Stopped(gap) => (gap.description().0, None),
            Self::Revoked => ("access_revoked", None),
            Self::Unavailable => ("unavailable", None),
            Self::Missing(p) => ("missing_connection", Some(p)),
            Self::Retired(p) => ("integration_retired", Some(p)),
            Self::Connection { app, reconnect } => (
                if reconnect {
                    "reconnect_required"
                } else {
                    "connection_unavailable"
                },
                Some(app),
            ),
            Self::App(p) => ("provider_failed", Some(p)),
            Self::Read(reason) => (reason.reason(), Some("plugin")),
            Self::Temporary(_) => ("model_temporary", None),
            Self::Model => ("model_error", None),
        }
    }
}

/// Log each dispatched tool call once with its outcome and latency.
pub(super) struct Trace {
    pub offer: Arc<Offer>,
    pub stats: Arc<Stats>,
    pub failure: Arc<OnceLock<Failure>>,
    pub started: Mutex<HashMap<rig_core::effect::EffectId, Instant>>,
}

/// What a successful tool output says, from counts and fixed markers only.
fn result(text: Option<&str>) -> (&'static str, Option<&'static str>, Shape) {
    let Some(value) = text.and_then(|t| serde_json::from_str::<Value>(t).ok()) else {
        // Plain text outputs are host-written, such as the draft notice.
        let drafted = text.is_some_and(|t| t.starts_with("Draft only."));
        return (
            if drafted { "drafted" } else { "ok" },
            None,
            Shape::default(),
        );
    };
    match value["status"].as_str() {
        Some("draft") => return ("drafted", None, Shape::default()),
        Some("uncertain") => return ("uncertain", Some("unconfirmed_write"), Shape::default()),
        Some("failed") => return ("error", Some("tool_failed"), Shape::default()),
        Some("not_run" | "not_added" | "unavailable") => {
            return ("skipped", Some("not_run"), Shape::default());
        }
        _ => {}
    }
    if value["generated"] == false || value["rendered"] == false {
        return ("rejected", Some("visual_unavailable"), Shape::default());
    }
    if value["refused"].is_string() || value["ok"] == false {
        return ("rejected", Some("tool_refused"), Shape::default());
    }
    if value["saved"] == false {
        return ("rejected", Some("memory_rejected"), Shape::default());
    }
    if value["operation_failed"] == true {
        // A provider failure the model may explain. Never an empty result.
        let reason = match value["reason"].as_str() {
            Some("denied") => "denied",
            Some("permission_denied") => "permission_denied",
            Some("policy_denied") => "policy_denied",
            Some("response_too_large") => "response_too_large",
            Some("tool_error") => "tool_error",
            Some("tool_changed") => "tool_changed",
            Some("timeout") => "timeout",
            Some("not_found") => "not_found",
            Some("rate_limited") => "rate_limited",
            _ => "provider_failed",
        };
        return ("unavailable", Some(reason), Shape::default());
    }
    let shape = Shape::of(&value);
    (shape.outcome(), None, shape)
}

impl AgentHook for Trace {
    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        if event.tool_name().is_some() {
            self.stats.calls.fetch_add(1, Ordering::Relaxed);
            self.started
                .lock()
                .unwrap()
                .insert(event.id, Instant::now());
        }
        DispatchAction::Proceed
    }

    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let Some(tool) = event.tool_name() else {
            return OutcomeAction::proceed();
        };
        if event.tool_result().is_some_and(|r| r.is_skipped()) {
            return OutcomeAction::proceed();
        }
        let start = self.started.lock().unwrap().remove(&event.id);
        let elapsed_ms = start.map(ms);
        let record = |outcome: &'static str| {
            if let Some((app, write)) = self.offer.activity_binding(tool) {
                self.stats.metrics.action(app, tool, write, outcome);
            }
        };
        match event.tool_result().filter(|r| r.is_success()) {
            Some(r) => {
                let structured = r.output().as_json().map(Value::to_string);
                let (outcome, reason, shape) =
                    result(r.output().as_text().or(structured.as_deref()));
                self.stats.metrics.result(
                    tool,
                    r.output().as_text().or(structured.as_deref()),
                    elapsed_ms,
                );
                record(outcome);
                self.stats.record_tool(tool, outcome, reason);
                if reason.is_some() {
                    tracing::warn!(
                        event = "tool.call",
                        tool,
                        turn = event.turn,
                        outcome,
                        reason,
                        elapsed_ms,
                        "tool call"
                    );
                } else {
                    tracing::info!(
                        event = "tool.call",
                        tool,
                        turn = event.turn,
                        outcome,
                        count = shape.count,
                        empty = shape.empty(),
                        partial = shape.partial,
                        elapsed_ms,
                        "tool call"
                    );
                }
            }
            None => {
                let (reason, provider) = self
                    .failure
                    .get()
                    .map(|f| f.label())
                    .unwrap_or(("tool_error", None));
                self.stats.metrics.failure(tool, reason, elapsed_ms);
                record("error");
                self.stats.record_tool(tool, "error", Some(reason));
                tracing::warn!(
                    event = "tool.call",
                    tool,
                    turn = event.turn,
                    outcome = "error",
                    reason,
                    provider,
                    elapsed_ms,
                    "tool call"
                );
            }
        }
        OutcomeAction::proceed()
    }

    async fn on_invalid_tool_call(
        &self,
        _: &HookContext,
        event: &rig_agent::run::InvalidToolCallContext,
    ) -> Option<rig_agent::run::InvalidToolCallAction> {
        use rig_agent::run::InvalidToolCallReason as R;
        let reason = match event.reason {
            R::UnknownTool => "unknown_tool",
            R::DisallowedByToolChoice => "disallowed_tool",
            R::MalformedArguments { .. } => "invalid_arguments",
            _ => "invalid_call",
        };
        // Only a registered name is safe to log.
        let tool = event
            .available_tools
            .iter()
            .find(|t| **t == event.tool_name)
            .map(String::as_str);
        self.stats.invalid();
        self.stats
            .record_tool(tool.unwrap_or("unknown"), "rejected", Some(reason));
        tracing::warn!(
            event = "tool.rejected",
            tool,
            reason,
            invalid_calls = self.stats.invalid.load(Ordering::Relaxed),
            "model tool call rejected"
        );
        None
    }
}

/// The single summary event for one investigation.
pub(super) fn finish(
    model: &str,
    stats: &Stats,
    start: Instant,
    tools: Result<(), &'static str>,
    result: &Result<Answer, Failure>,
) {
    if let Some(trace) = &stats.transcript {
        trace.lock().unwrap().error = stats
            .terminal
            .get()
            .or(stats.partial.get())
            .copied()
            .or_else(|| match result {
                Err(failure) => Some(failure.label().0),
                Ok(answer) => answer
                    .notes
                    .gap
                    .filter(|gap| *gap != Gap::Empty)
                    .map(|gap| gap.description().0),
            });
    }
    let offered = stats.offered.load(Ordering::Relaxed);
    let calls = stats.calls.load(Ordering::Relaxed);
    let rounds = stats.rounds.load(Ordering::Relaxed);
    let requests = stats.requests.load(Ordering::Relaxed);
    let invalid_calls = stats.invalid.load(Ordering::Relaxed);
    let corrections = stats.corrections.load(Ordering::Relaxed);
    let elapsed_ms = ms(start);
    match result {
        Ok(answer) => {
            let notes = &answer.notes;
            let reason = if let Some(gap) = notes.gap {
                gap.description().0
            } else if notes.draft.is_some() {
                "drafted"
            } else if let Some(reason) = stats.partial.get() {
                *reason
            } else if let Err(off) = tools {
                off
            } else if offered == 0 {
                "no_tools_offered"
            } else if calls == 0 {
                "model_chose_no_tools"
            } else {
                "answered_with_tools"
            };
            tracing::info!(
                event = "agent.run",
                model,
                outcome = if notes.gap.is_none_or(|g| g == super::Gap::Empty)
                    && stats.partial.get().is_none()
                {
                    "answered"
                } else {
                    "partial"
                },
                reason,
                tools_offered = offered,
                tool_calls = calls,
                rounds,
                requests,
                invalid_calls,
                corrections,
                unavailable = notes.unavailable.len(),
                elapsed_ms,
                "investigation finished"
            );
        }
        Err(failure) => {
            // A refused reply ends the run as a model failure in Rig. Name
            // the local cause instead of blaming the model or its setup.
            let (reason, provider) = failure.label();
            let cause = stats.terminal.get().copied();
            let reason = match (failure, cause) {
                (Failure::Model, Some(cause)) => terminal_class(cause),
                _ => reason,
            };
            tracing::warn!(
                event = "agent.run",
                model,
                outcome = "failed",
                reason,
                cause,
                provider,
                tools_offered = offered,
                tool_calls = calls,
                rounds,
                requests,
                invalid_calls,
                corrections,
                elapsed_ms,
                "investigation finished"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_after_a_refused_call_counts_one_correction() {
        let (log, _guard) = crate::telemetry::capture::Capture::start();
        let stats = Stats::default();
        stats.accepted(1);
        stats.invalid();
        stats.accepted(2);
        stats.accepted(3);
        let lines = log.lines("tool.correction");
        assert_eq!(lines.len(), 1, "{:?}", log.events());
        for field in [
            "outcome=corrected",
            "turn=2",
            "corrections=1",
            "invalid_calls=1",
        ] {
            assert!(lines[0].contains(field), "{field} in {}", lines[0]);
        }
        log.assert_safe(&[]);
    }

    #[test]
    fn terminal_classes_keep_limits_calls_and_replies_apart() {
        assert_eq!(terminal_class("invalid_arguments"), "invalid_call");
        assert_eq!(terminal_class("truncated_reply"), "incomplete_reply");
        assert_eq!(terminal_class("anything else"), "model_error");
    }

    #[test]
    fn tool_outputs_are_classified_without_guessing_empty() {
        assert_eq!(result(Some(r#"{"projects":[]}"#)).0, "empty");
        assert_eq!(
            result(Some(r#"{"projects":[1],"next_cursor":"x"}"#)).0,
            "partial"
        );
        assert_eq!(
            result(Some(r#"{"provider":"linear","operation_failed":true}"#)).0,
            "unavailable"
        );
        assert_eq!(
            result(Some("Draft only. Hoot will show the exact preview.")).0,
            "drafted"
        );
        assert_eq!(result(Some(r#"{"name":"x"}"#)).0, "ok");
        assert_eq!(result(None).0, "ok");
        for (raw, expected) in [
            (
                r#"{"generated":false,"reason":"private"}"#,
                "visual_unavailable",
            ),
            (
                r#"{"status":"uncertain","note":"private"}"#,
                "unconfirmed_write",
            ),
            (
                r#"{"operation_failed":true,"reason":"response_too_large"}"#,
                "response_too_large",
            ),
            (
                r#"{"operation_failed":true,"reason":"private"}"#,
                "provider_failed",
            ),
        ] {
            assert_eq!(result(Some(raw)).1, Some(expected));
        }
    }
}

#[test]
fn native_evidence_trace_marks_partial_and_failed_reads() {
    use crate::agent::plugin::native_evidence;
    let partial = native_evidence(Some(serde_json::json!({"text": ["prefix".repeat(2000)]})));
    assert_eq!(result(Some(&partial.render())).0, "partial");
    let unavailable = native_evidence(None);
    let (outcome, reason, _) = result(Some(&unavailable.render()));
    assert_eq!(outcome, "unavailable");
    assert_eq!(reason, Some("provider_failed"));
    let empty = native_evidence(Some(serde_json::json!({"text": []})));
    assert_eq!(result(Some(&empty.render())).0, "empty");
}
