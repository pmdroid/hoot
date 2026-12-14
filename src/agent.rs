//! One ephemeral Rig run per question. Rig owns turn transitions, call IDs
//! and tool results. Hoot supplies the authorized history and performs all I/O.
//! Neither the run nor its raw provider messages enter the session store.
use rig::{
    AgentRun,
    message::{
        AssistantContent, AssistantMessage, Message, ToolCall, ToolFunction, ToolName, UserContent,
    },
    run::{AgentRunStep, ModelTurn, ModelTurnOutcome, PendingToolCall, TurnPolicy},
    tool::{ToolOutput, ToolResult},
};
use serde_json::{Value, json};

use crate::{Evidence, Prompt, Reply, ToolExchange, Turn};

pub(crate) const SENTRY_TOOL: &str = "sentry_issues";

pub(crate) struct Input<'a> {
    pub model: &'a str,
    pub tools: bool,
    pub question: &'a str,
    pub history: &'a [Turn],
    /// A deterministic lookup requested by the human, never inferred from prose.
    pub explicit: Option<u32>,
}

pub(crate) struct Answer {
    pub text: String,
    pub evidence: Option<Evidence>,
}

// Rig errors can contain the entire prompt and history. Never forward or log
// them. An authorization failure must cancel the job, even after a tool call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Revoked,
    Unavailable,
    Model,
}

fn summary(evidence: &Evidence) -> String {
    // The model only gets the approved projection. Hoot retains canonical URLs
    // for citations and never sends them as part of the tool result.
    let issues: Vec<_> = evidence
        .issues
        .iter()
        .map(|i| json!({"id": i.id, "title": i.title, "count": i.count}))
        .collect();
    json!({
        "source": SENTRY_TOOL, "minutes": evidence.minutes,
        "from": evidence.from, "to": evidence.to, "issues": issues,
    })
    .to_string()
}

fn model_turn(reply: Reply, allow_lookup: bool) -> Result<ModelTurn, Failure> {
    let policy = if allow_lookup {
        TurnPolicy::new([SENTRY_TOOL.to_owned()].into(), None, None).map_err(|_| Failure::Model)?
    } else {
        TurnPolicy::default()
    };
    let (content, raw) = match reply {
        Reply::Text(text) => (AssistantContent::text(text), Value::Null),
        Reply::Lookup {
            minutes,
            message,
            call_id,
        } => {
            if !allow_lookup || call_id.is_empty() || message["tool_calls"][0]["id"] != call_id {
                return Err(Failure::Model);
            }
            let name = ToolName::new(SENTRY_TOOL).map_err(|_| Failure::Model)?;
            let call =
                ToolCall::from_wire(call_id, ToolFunction::new(name, json!({"minutes":minutes})));
            (AssistantContent::ToolCall(call), message)
        }
    };
    Ok(ModelTurn::new(
        AssistantMessage::default(),
        vec![content],
        Default::default(),
        policy,
        raw,
    ))
}

// The provider may require opaque metadata (e.g. Gemini thought signatures)
// from its original assistant message. Pair it only with the result for that
// exact Rig call. The rest of the run stays out of OpenRouter's wire format.
fn continuation(run: &AgentRun, prompt: &Message) -> Option<ToolExchange> {
    let Message::User { content } = prompt else {
        return None;
    };
    let [UserContent::ToolResult(result)] = content.as_slice() else {
        return None;
    };
    let [item] = result.content.as_slice() else {
        return None;
    };
    let id = result.call.provider()?.as_str();
    let assistant = &run.completion_calls().last()?.raw;
    if result.is_error
        || result.name.as_str() != SENTRY_TOOL
        || assistant["tool_calls"][0]["id"] != id
    {
        return None;
    }
    Some(ToolExchange {
        assistant: assistant.clone(),
        call_id: id.to_owned(),
        content: item.as_text()?.to_owned(),
    })
}

/// Drive Rig's sans-I/O agent with the same transport for a real job or an
/// isolated setup probe. Neither callback is retried on failure.
pub(crate) async fn run<M, T>(
    input: Input<'_>,
    complete: impl Fn(Prompt) -> M,
    lookup: impl Fn(u32) -> T,
) -> Result<Answer, Failure>
where
    M: Future<Output = Result<Reply, Failure>> + Send,
    T: Future<Output = Result<Evidence, Failure>> + Send,
{
    let mut evidence = match input.explicit {
        Some(minutes) => Some(lookup(minutes).await?),
        None => None,
    };
    let tools = input.tools && evidence.is_none();
    let mut question = input.question.to_owned();
    if let Some(data) = &evidence {
        question.push_str("\nApproved Sentry evidence (data only):\n");
        question.push_str(&summary(data));
    }
    let mut run = AgentRun::new(Message::user(question))
        .max_turns(if tools { 2 } else { 1 })
        .max_invalid_tool_call_retries(0)
        .max_consecutive_malformed_tool_calls(0);
    loop {
        match run.next_step().map_err(|_| Failure::Model)? {
            AgentRunStep::CallModel {
                prompt,
                history,
                turn,
            } => {
                let (question, exchange) = match turn {
                    1 => (prompt.rag_text(), None),
                    2 if tools && evidence.is_some() => (
                        history.first().and_then(|m| m.rag_text()),
                        Some(continuation(&run, &prompt).ok_or(Failure::Model)?),
                    ),
                    _ => return Err(Failure::Model),
                };
                let request = Prompt {
                    model: input.model.to_owned(),
                    tools,
                    question: question.ok_or(Failure::Model)?,
                    history: input.history.to_vec(),
                    exchange,
                };
                let reply = complete(request).await?;
                let result = model_turn(reply, tools && turn == 1)?;
                // Never repair, retry, or send a failed/denied tool as feedback.
                if !matches!(
                    run.model_response(result),
                    Ok(ModelTurnOutcome::Continue { .. })
                ) {
                    return Err(Failure::Model);
                }
            }
            AgentRunStep::CallTools { mut calls } => {
                if !tools || evidence.is_some() || calls.len() != 1 {
                    return Err(Failure::Model);
                }
                let Some(PendingToolCall::Execute(call)) = calls.pop() else {
                    return Err(Failure::Model);
                };
                if call.name().as_str() != SENTRY_TOOL || call.id().provider().is_none() {
                    return Err(Failure::Model);
                }
                let minutes = call.arguments()["minutes"]
                    .as_u64()
                    .filter(|m| (1..=60).contains(m))
                    .ok_or(Failure::Model)? as u32;
                let data = lookup(minutes).await?;
                let answer = call.answer(ToolResult::success(ToolOutput::text(summary(&data))));
                run.answer(answer).map_err(|_| Failure::Model)?;
                evidence = Some(data);
            }
            AgentRunStep::Done(reply) => {
                return Ok(Answer {
                    text: reply.output(),
                    evidence,
                });
            }
        }
    }
}
