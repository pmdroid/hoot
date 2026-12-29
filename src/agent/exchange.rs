//! What a turn read from connected apps, kept with the turn as Rig messages.
//! The next question in the thread then continues the same Rig conversation
//! instead of starting from the answers alone.
use super::{extra, plugin};
use crate::providers::openrouter::compact::evidence;
use rig_agent::completion::{
    Message,
    message::{
        AssistantContent, AssistantMessage, ToolCall, ToolFunction, ToolName, ToolResultContent,
        UserContent,
    },
};
use std::sync::Arc;

/// Room for one stored result and for all stored results of one turn, as
/// serialized bytes. Longer results keep both ends and their metadata.
const RESULT: usize = 6 * 1024;
const TURN: usize = 24 * 1024;
const ARGUMENTS: usize = 2 * 1024;
/// A file the agent wrote, so that the next question can change it.
const FILE: usize = 12 * 1024;

/// Reads of connected apps and written files are kept. Slack is read live, `MEMORY.md` is
/// attached fresh, and guides, visuals and Hoot's own tools belong to one run.
pub(super) fn kept(name: &str) -> bool {
    name == crate::files::TOOL
        || !(extra::host_owned(name)
            || extra::retired(name)
            || super::sandbox::owned(name)
            || super::implementer::owned(name)
            || name == super::ask::NAME
            || name == super::reply::POST
            || name == super::reply::EDIT
            || name == super::LOAD_SKILL
            || name == plugin::LOAD_IMPORTED_SKILL
            || name == crate::custom_skills::TOOL_NAME
            || name == plugin::TOOL_SEARCH
            || name == super::probe::NAME
            || super::tool_alias(name).is_some()
            || name.starts_with("hoot_"))
}

/// A link reference is valid only in the run that registered it.
fn unlink(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            fields.remove("evidence_id");
            fields.values_mut().for_each(unlink);
        }
        serde_json::Value::Array(values) => values.iter_mut().for_each(unlink),
        _ => (),
    }
}

/// The tool calls and results after the current question, newest first until the turn's
/// room is used, then in their original order. `stored` gives the name each tool is kept under.
pub(super) fn capture(messages: &[Arc<Message>], stored: &dyn Fn(&str) -> String) -> Vec<Message> {
    let asked = messages
        .iter()
        .rposition(|m| matches!(&**m, Message::User { .. }) && m.results().next().is_none());
    let messages = &messages[asked.map_or(0, |at| at + 1)..];
    let results: Vec<_> = messages.iter().flat_map(|m| m.results()).collect();
    let mut left = TURN;
    let mut pairs = Vec::new();
    let calls = messages.iter().filter_map(|m| match &**m {
        Message::Assistant(turn) => Some(turn.tool_calls()),
        _ => None,
    });
    for call in calls.flatten().collect::<Vec<_>>().into_iter().rev() {
        let arguments = call.function.arguments_json().len();
        let Some(result) = results.iter().find(|r| r.call == call.id) else {
            continue;
        };
        let room = if call.function.name.as_str() == crate::files::TOOL {
            FILE
        } else {
            ARGUMENTS
        };
        if !kept(call.function.name.as_str()) || result.is_error || arguments > room {
            continue;
        }
        let mut text = result
            .content
            .iter()
            .map(|part| part.to_text("[image]"))
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(mut data) = serde_json::from_str(&text) {
            unlink(&mut data);
            text = data.to_string();
        }
        let text = evidence(&text, RESULT);
        let Some(room) = left.checked_sub(text.len() + arguments) else {
            break;
        };
        left = room;
        // Provider metadata belongs to the turn that made the call.
        let call = ToolCall::new(call.id.clone(), renamed(&call.function, stored));
        let result = call.result(vec![ToolResultContent::text(text)]);
        pairs.push((call, result));
    }
    pairs
        .into_iter()
        .rev()
        .flat_map(|(call, result)| {
            [
                Message::Assistant(AssistantMessage::new(vec![AssistantContent::ToolCall(
                    call,
                )])),
                Message::tool_results(vec![result]),
            ]
        })
        .collect()
}

fn renamed(function: &ToolFunction, name: &dyn Fn(&str) -> String) -> ToolFunction {
    let mut function = function.clone();
    if let Ok(name) = ToolName::new(name(function.name.as_str())) {
        function.name = name;
    }
    function
}

/// Give every tool call in a conversation the name `name` returns.
pub(super) fn rename(messages: &mut [Message], name: &dyn Fn(&str) -> String) {
    for message in messages {
        if let Message::Assistant(turn) = message {
            for part in &mut turn.content {
                if let AssistantContent::ToolCall(call) = part {
                    call.function = renamed(&call.function, name);
                }
            }
        }
    }
}

/// Models reuse call IDs between runs. Give stored calls IDs of their own,
/// the names this run offers the tools under, and drop calls of tools it is not
/// offered, with their results.
pub(crate) fn renumber(
    messages: Vec<Message>,
    turn: usize,
    offered: &impl Fn(&str) -> Option<String>,
) -> Vec<Message> {
    let mut n = 0;
    let mut id = None;
    messages
        .into_iter()
        .filter_map(|message| match message {
            Message::Assistant(old) => {
                id = None;
                let call = old.tool_calls().next()?;
                let name = offered(call.function.name.as_str())?;
                let function = renamed(&call.function, &|_| name.clone());
                let call = ToolCall::from_wire(format!("past_{turn}_{n}"), function);
                n += 1;
                id = Some(call.id.clone());
                Some(Message::Assistant(AssistantMessage::new(vec![
                    AssistantContent::ToolCall(call),
                ])))
            }
            Message::User { content } => {
                let id = id.take()?;
                let result = content.into_iter().find_map(|part| match part {
                    UserContent::ToolResult(mut result) => {
                        result.call = id.clone();
                        Some(result)
                    }
                    _ => None,
                })?;
                Some(Message::tool_results(vec![result]))
            }
            Message::System { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, args: serde_json::Value, result: &str) -> [Arc<Message>; 2] {
        let call = ToolCall::from_wire(id, ToolFunction::new(ToolName::new(name).unwrap(), args));
        let result = call.result(vec![ToolResultContent::text(result)]);
        [
            Arc::new(Message::Assistant(AssistantMessage::new(vec![
                AssistantContent::text("PLANTED reasoning"),
                AssistantContent::ToolCall(call),
            ]))),
            Arc::new(Message::tool_results(vec![result])),
        ]
    }

    #[test]
    fn only_connected_app_results_are_kept_and_they_stay_paired() {
        let mut messages = vec![Arc::new(Message::user("old"))];
        messages.extend(call("old", "sentry_issue", json!({}), "PLANTED old"));
        messages.push(Arc::new(Message::user("question")));
        for (n, (name, result)) in [
            ("memory_read", "PLANTED memory"),
            ("slack_read_thread", "PLANTED slack"),
            ("artifact_create_html", "PLANTED page"),
            ("tool_search", "PLANTED search"),
            (
                "sentry_issue",
                r#"{"evidence_id":"PLANTED","rows":[{"evidence_id":"PLANTED","title":"Timeout"}]}"#,
            ),
            ("github_pr", "Pull request 72"),
        ]
        .into_iter()
        .enumerate()
        {
            messages.extend(call(&n.to_string(), name, json!({}), result));
        }
        let stored = capture(&messages, &str::to_owned);
        assert_eq!(stored.len(), 4);
        let wire = serde_json::to_string(&stored).unwrap();
        assert!(!wire.contains("PLANTED"), "{wire}");
        assert!(wire.contains("Timeout") && wire.contains("Pull request 72"));
        assert!(wire.find("Timeout") < wire.find("Pull request 72"));
        let again: Vec<Message> = serde_json::from_str(&wire).unwrap();
        let some = renumber(again.clone(), 1, &|name| {
            (name != "sentry_issue").then(|| name.to_owned())
        });
        assert!(rig_core::conversation::pairing::validate(&some).is_ok());
        assert!(some.len() == 2 && !serde_json::to_string(&some).unwrap().contains("Timeout"));
        let replay = renumber(again, 3, &|name| Some(name.to_owned()));
        let wire = serde_json::to_string(&replay).unwrap();
        assert_eq!(wire.matches("past_3_0").count(), 2, "{wire}");
        assert_eq!(wire.matches("past_3_1").count(), 2);
        assert!(rig_core::conversation::pairing::validate(&replay).is_ok());
    }

    #[test]
    fn long_turns_keep_the_newest_results_within_the_limit() {
        let messages: Vec<_> = (0..40)
            .flat_map(|n| {
                call(
                    &n.to_string(),
                    "ci_log",
                    json!({"job":n}),
                    &json!({"job":n,"log":"x".repeat(20_000)}).to_string(),
                )
            })
            .collect();
        let stored = capture(&messages, &str::to_owned);
        let wire = serde_json::to_string(&stored).unwrap();
        assert!(wire.len() < 2 * TURN, "{}", wire.len());
        assert!(stored.len() >= 6 && stored.len() < 80);
        assert!(wire.contains(r#""job":39"#) && !wire.contains(r#""job":0,"#));
    }
}
