//! The result an Implementer job posts in its thread.
//!
//! The host writes the frame: how the job ended, the commands it ran with
//! the states the guest reported, the files its edits touched, and the
//! directions that came too late. The model's own closing text is included,
//! clipped, as what it said, never as proof that anything ran. The text is
//! posted as plain text, so nothing in it becomes a mention or a link.
use hoot_sandbox_protocol::edit::ChangeAction;

use super::jobs::{State, Status};
use super::run::{End, Ledger};
use crate::sandbox::ops::EditState;
use crate::sandbox::shell::ShellState;

/// The most commands listed. The rest are counted.
const COMMANDS: usize = 12;
/// The most characters of the model's closing text.
const MODEL_TEXT: usize = 1_500;
/// The most characters of one late direction.
const DIRECTION: usize = 200;

/// `text` cut to `max` characters, control characters dropped, with an
/// ellipsis when cut.
pub(crate) fn clip(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    let clean = clean.trim();
    if clean.chars().count() <= max {
        return clean.to_owned();
    }
    let mut cut: String = clean.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// How a command ended, in a few fixed words.
pub(crate) fn shell_state(state: &ShellState) -> String {
    match state {
        ShellState::Running => "still running".into(),
        ShellState::Completed { exit_code } => format!("exit {exit_code}"),
        ShellState::Failed {
            exit_code: Some(code),
            ..
        } => format!("exit {code}"),
        ShellState::Failed {
            signal: Some(signal),
            ..
        } => format!("killed by signal {signal}"),
        ShellState::Failed { .. } => "failed to start".into(),
        ShellState::TimedOut => "timed out".into(),
        ShellState::Cancelled => "cancelled".into(),
        ShellState::Refused { error, .. } => format!("refused ({error})"),
        ShellState::Lost { .. } => "result lost".into(),
        ShellState::Unknown { .. } => "state unknown".into(),
    }
}

/// What an edit did, in a few words with the paths it touched.
pub(crate) fn edit_state(state: &EditState) -> String {
    match state {
        EditState::Applied { changed } => changed
            .iter()
            .map(|change| {
                let verb = match change.action {
                    ChangeAction::Added => "added",
                    ChangeAction::Deleted => "deleted",
                    _ => "changed",
                };
                format!("{verb} {}", clip(&change.path, 120))
            })
            .collect::<Vec<_>>()
            .join(", "),
        EditState::Conflict { path, .. } => {
            format!("not applied: {} did not match", clip(path, 120))
        }
        EditState::Refused { .. } => "not applied: refused".into(),
        EditState::Unknown { .. } => "may or may not have been applied".into(),
    }
}

fn ended(state: State, early: Option<End>) -> String {
    match (state, early) {
        (State::Succeeded, _) => "finished".into(),
        (State::Expired, _) => "ran out of time".into(),
        (_, Some(End::Revoked(reason))) => {
            format!("stopped: its model can no longer be used ({reason})")
        }
        (_, Some(End::ToolCallLimit)) => "stopped: it used all of its tool calls".into(),
        (_, Some(End::SpendLimit)) => "stopped: it used all of its budget".into(),
        (_, Some(End::Sandbox(crate::sandbox::tools::THREAD_BUSY))) => {
            "failed: another sandbox in this thread was still running".into()
        }
        (_, Some(End::Sandbox(_))) => "failed: its sandbox could not be started".into(),
        (_, Some(End::Ungranted)) => "failed: it was never granted a model and sandbox".into(),
        (_, Some(End::Model)) => "failed: the model did not answer".into(),
        (_, Some(End::Busy)) => {
            "failed: the model provider stayed rate-limited or unavailable".into()
        }
        _ => "failed".into(),
    }
}

/// The result to post for a job that its worker closed.
pub(crate) fn text(
    status: &Status,
    early: Option<End>,
    model: &str,
    ledger: &Ledger,
    too_late: &[String],
) -> String {
    let mut out = format!("Background Implementer {}.", ended(status.state, early));
    out.push_str(&format!(
        "\nUsed {} of {} tool calls.",
        status.tool_calls, status.max_tool_calls
    ));
    if ledger.applied > 0 {
        out.push_str(&format!(
            "\nApplied {} direction{} from the requester.",
            ledger.applied,
            if ledger.applied == 1 { "" } else { "s" }
        ));
    }
    if ledger.commands.is_empty() {
        out.push_str("\nNo command ran.");
    } else {
        out.push_str("\nCommands run:");
        for (index, state) in ledger.commands.iter().take(COMMANDS).enumerate() {
            out.push_str(&format!("\n• Command {} → {state}", index + 1));
        }
        if ledger.commands.len() > COMMANDS {
            out.push_str(&format!(
                "\n• and {} more",
                ledger.commands.len() - COMMANDS
            ));
        }
    }
    let edits: Vec<&String> = ledger.edits.iter().filter(|e| !e.is_empty()).collect();
    if !edits.is_empty() {
        out.push_str("\nFile edits:");
        for edit in edits.iter().take(COMMANDS) {
            out.push_str(&format!("\n• {edit}"));
        }
    }
    if !ledger.refused.is_empty() {
        out.push_str(&format!(
            "\nRefused {} call{} to tools the Implementer does not have.",
            ledger.refused.len(),
            if ledger.refused.len() == 1 { "" } else { "s" }
        ));
    }
    let model = clip(model, MODEL_TEXT);
    if !model.is_empty() {
        out.push_str("\nThe model's summary (not verified): ");
        out.push_str(&model);
    }
    if !too_late.is_empty() {
        out.push_str("\nThese directions came too late and were not applied:");
        for direction in too_late {
            out.push_str(&format!("\n• {}", clip(direction, DIRECTION)));
        }
    }
    out.push_str("\nThe workspace was deleted.");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_waited_too_long_for_its_thread_says_so() {
        let busy = End::Sandbox(crate::sandbox::tools::THREAD_BUSY);
        assert_eq!(
            ended(State::Failed, Some(busy)),
            "failed: another sandbox in this thread was still running"
        );
        assert_eq!(
            ended(State::Failed, Some(End::Sandbox("start_failed"))),
            "failed: its sandbox could not be started"
        );
    }

    #[test]
    fn clip_drops_controls_and_marks_a_cut() {
        assert_eq!(clip("a\u{7}b\nc", 10), "ab c");
        assert_eq!(clip("abcdef", 4), "abc…");
    }

    #[test]
    fn command_states_are_fixed_words() {
        assert_eq!(
            shell_state(&ShellState::Completed { exit_code: 0 }),
            "exit 0"
        );
        assert_eq!(
            shell_state(&ShellState::Failed {
                exit_code: Some(2),
                signal: None,
                reason: None
            }),
            "exit 2"
        );
        assert_eq!(shell_state(&ShellState::Cancelled), "cancelled");
        assert_eq!(
            shell_state(&ShellState::Refused {
                error: "not_allowed",
                reason: "stale".into()
            }),
            "refused (not_allowed)"
        );
    }
}
