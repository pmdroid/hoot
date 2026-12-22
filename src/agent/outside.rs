//! Whether content the requester did not type in this message has entered
//! the run. Only the host sets the mark, at the points where such content is
//! attached or returned. Nothing the model says can set or clear it, and it
//! is never cleared: a paused run carries it into its continuation.
//!
//! Outside content is recalled channel memory, attached thread context
//! (earlier turns, the Slack thread, checkpoint, project and discovery
//! records), preloaded evidence, a choice label and every tool result except
//! the host-made ones in [`HOST_MADE`]. The current message, the host's own
//! instructions, reviewed tool declarations and guides, and workspace and
//! channel guidance are not.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Default)]
pub(crate) struct Outside(Arc<AtomicBool>);

impl Outside {
    /// `source` is a fixed host label for the log, never content.
    pub(crate) fn mark(&self, source: &'static str) {
        if !self.0.swap(true, Ordering::AcqRel) {
            tracing::info!(
                event = "agent.outside",
                reason = source,
                "outside content entered"
            );
        }
    }

    pub(crate) fn entered(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Host tools whose result is written by Hoot or computed only from what the
/// run already holds. A tool missing here counts as outside content, so a new
/// tool is covered until someone decides otherwise.
const HOST_MADE: [&str; 10] = [
    "update_plan",
    "wait",
    "check_run",
    "schedule_thread",
    "slack_set_response_mode",
    "hoot_list_connections",
    "hoot_manage_connection",
    "artifact_create_html",
    "artifact_render_png",
    "independent_review",
];

/// Whether the result of the registered tool `name` is outside content.
/// Plugins cannot declare a host-owned name, so the exemption stays the host's.
pub(super) fn tool(name: &str) -> bool {
    name != super::LOAD_SKILL && !(HOST_MADE.contains(&name) && super::extra::host_owned(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_is_shared_and_never_clears() {
        let outside = Outside::default();
        let seen = outside.clone();
        assert!(!seen.entered());
        outside.mark("test");
        outside.mark("again");
        assert!(seen.entered() && outside.entered());
    }

    #[test]
    fn reads_count_and_only_listed_host_results_do_not() {
        for name in [
            "slack_read_thread",
            "slack_read_channel",
            "slack_search_messages",
            "thread_project",
            "artifact_revise",
            "memory_read",
            "memory_write",
            "linear_get_issue",
            "linear_create_issue",
            "datadog_search_logs",
            "hoot_find_mcp_tools",
            "hoot_probe",
            crate::agent::LOAD_IMPORTED_SKILL,
            "a_tool_added_later",
        ] {
            assert!(tool(name), "{name}");
        }
        for name in HOST_MADE {
            assert!(super::super::extra::host_owned(name), "{name}");
            assert!(!tool(name), "{name}");
        }
        assert!(!tool(crate::agent::LOAD_SKILL));
    }
}
