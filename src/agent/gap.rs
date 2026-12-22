/// Only host decisions and validated response metadata select Slack copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gap {
    Context,
    Arguments,
    Memory,
    Repeated,
    Renderer,
    Mockups,
    Deadline,
    ProviderTimeout,
    Requests,
    Cost,
    Calls,
    Size,
    Incomplete,
    Unfinished,
    VisualUnfinished,
    Denied,
    Operation,
    Empty,
    Upstream,
    Configuration,
    Unknown,
}

impl Gap {
    pub fn stopped(reason: &str) -> Self {
        match reason {
            "deadline" => Self::Deadline,
            "cost_budget" | "cost_limit" => Self::Cost,
            "tool_budget" | "call_limit" => Self::Calls,
            "request_limit" => Self::Requests,
            "provider_timeout" => Self::ProviderTimeout,
            "context_limit" | "token_budget" | "token_limit" => Self::Size,
            "repeated_call" => Self::Repeated,
            "memory_arguments" => Self::Memory,
            "invalid_arguments" | "repair_limit" | "unknown_tool" | "malformed_call"
            | "tools_not_offered" => Self::Arguments,
            "truncated_reply" | "incomplete_reply" | "missing_reply" | "invalid_text"
            | "filtered_reply" | "missing_usage" | "invalid_cost" => Self::Incomplete,
            "answer_unfinished" => Self::Unfinished,
            "visual_unfinished" => Self::VisualUnfinished,
            "provider_failed" => Self::Operation,
            "access_denied" => Self::Denied,
            "model_temporary" => Self::Upstream,
            _ => Self::Unknown,
        }
    }

    pub fn description(self) -> (&'static str, &'static str) {
        match self {
            Self::Context => (
                "missing_context",
                "Which service or incident should I check, and for what time period?",
            ),
            Self::Arguments => (
                "invalid_arguments",
                "I couldn't find the right tool or validate its inputs. Which app should I use?",
            ),
            Self::Memory => (
                "memory_arguments",
                "I couldn't complete the memory change. To try again, ask me to save it again.",
            ),
            Self::Repeated => (
                "repeated_call",
                "I stopped a duplicate request. Please specify which check is still needed.",
            ),
            Self::Renderer => ("renderer_failed", crate::visuals::RENDER_FAILED),
            Self::Mockups => ("mockups_off", crate::visuals::MOCKUPS_OFF),
            Self::Deadline => ("deadline", "I ran out of time. Try a shorter time window."),
            Self::ProviderTimeout => (
                "provider_timeout",
                "The model provider timed out. Please try again.",
            ),
            Self::Requests => ("request_limit", "I reached the model request limit."),
            Self::Cost => (
                "cost_limit",
                "I reached the cost limit for this investigation. Try a narrower question.",
            ),
            Self::Calls => (
                "call_limit",
                "I reached the tool call limit. Ask about one remaining check.",
            ),
            Self::Size => (
                "context_limit",
                "The investigation exceeded the text limit. Try a smaller request.",
            ),
            Self::Incomplete => (
                "incomplete_reply",
                "I received an incomplete answer. Please try a shorter question.",
            ),
            Self::Unfinished => (
                "answer_unfinished",
                "The answer was too long to finish. Try a smaller request.",
            ),
            Self::VisualUnfinished => (
                "visual_unfinished",
                "The mock was too large to finish. Try a smaller change.",
            ),
            Self::Denied => (
                "access_denied",
                "Access to this operation was denied. Ask an admin to check permissions.",
            ),
            Self::Operation => (
                "provider_failed",
                "I couldn't verify the requested lookup. Try that check again later.",
            ),
            Self::Empty => (
                "empty_result",
                "The lookup returned no matches. Try a different filter or time range.",
            ),
            Self::Upstream => (
                "upstream_unavailable",
                "The answer service could not complete this request right now. Please try again later.",
            ),
            Self::Configuration => (
                "model_configuration",
                "The configured model ID is invalid. Ask an admin to check the model in Apps.",
            ),
            Self::Unknown => (
                "investigation_failed",
                "I couldn't complete the investigation. Please share the reference with an admin.",
            ),
        }
    }
}
