//! Allowlisted diagnostics for agent, plugin, provider and connection events.
//!
//! Every field is a fixed label, a trusted identifier (plugin, provider,
//! operation, registered tool name, validated model ID), a number or a
//! boolean. Never pass request or response bodies, URLs, headers, prompts,
//! credentials, error strings, source code or plugin output to an event,
//! including at debug level. Field names are shared with the Slack and queue
//! events: `event`, `stage`, `outcome`, `reason`, `elapsed_ms`, `attempt`,
//! and `run_id` on the enclosing span.
use std::time::Instant;

use anyhow::Result;
use serde_json::Value;

/// A safe failure class. Labels are stable so operators can filter on them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Timeout,
    Connect,
    RateLimited,
    Unavailable,
    Unauthorized,
    Rejected,
    GraphqlErrors,
    GraphqlPartial,
    WriteRejected,
    TooLarge,
    Truncated,
    InvalidResponse,
    PluginException,
    PluginTimeout,
    PluginOutput,
    PluginContract,
    Busy,
    Credential,
    HostCheck,
}

impl Class {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Connect => "connect",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "upstream_unavailable",
            Self::Unauthorized => "unauthorized",
            Self::Rejected => "http_rejected",
            Self::GraphqlErrors => "graphql_errors",
            Self::GraphqlPartial => "graphql_partial",
            Self::WriteRejected => "write_rejected",
            Self::TooLarge => "too_large",
            Self::Truncated => "truncated",
            Self::InvalidResponse => "invalid_response",
            Self::PluginException => "plugin_exception",
            Self::PluginTimeout => "plugin_timeout",
            Self::PluginOutput => "plugin_output",
            Self::PluginContract => "plugin_contract",
            Self::Busy => "busy",
            Self::Credential => "credential",
            Self::HostCheck => "host_check",
        }
    }

    /// Fixed recovery guidance for an operator. Never includes vendor text.
    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Timeout | Self::Unavailable | Self::Truncated => {
                "provider slow or unavailable, retry later"
            }
            Self::Connect => "check outbound network and DNS from this host",
            Self::RateLimited | Self::Busy => "rate or concurrency limit, retry later",
            Self::Unauthorized | Self::Credential => {
                "reconnect or rotate the credential in Apps, then test it"
            }
            Self::Rejected | Self::GraphqlErrors | Self::GraphqlPartial | Self::WriteRejected => {
                "provider refused the request, test the connection and its scopes in Apps"
            }
            Self::TooLarge => "response exceeded the size limit, narrow the request",
            Self::InvalidResponse | Self::HostCheck => {
                "response failed host checks, report the run_id"
            }
            Self::PluginException
            | Self::PluginTimeout
            | Self::PluginOutput
            | Self::PluginContract => "bundled plugin failed, report the run_id",
        }
    }
}

/// A classified failure carried by `anyhow`. Attach it as the error or as
/// context. Its `Display` is the fixed message the caller chose.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fault {
    pub class: Class,
    pub status: Option<u16>,
    message: &'static str,
}

impl Fault {
    pub(crate) fn new(class: Class, message: &'static str) -> Self {
        Self {
            class,
            status: None,
            message,
        }
    }

    pub(crate) fn status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for Fault {}

/// The safe class and HTTP status of an error. Unclassified temporary
/// failures count as upstream unavailability; anything else is a host check.
pub(crate) fn classify(e: &anyhow::Error) -> (Class, Option<u16>) {
    if let Some(f) = e.downcast_ref::<Fault>() {
        return (f.class, f.status);
    }
    if e.downcast_ref::<crate::providers::retry::Temporary>()
        .is_some()
    {
        return (Class::Unavailable, None);
    }
    if e.downcast_ref::<tokio::sync::TryAcquireError>().is_some() {
        return (Class::Busy, None);
    }
    (Class::HostCheck, None)
}

pub(crate) fn ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

/// The bounded size of a successful result. Only numbers and booleans are
/// derived from the data, never its content.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shape {
    pub count: Option<u64>,
    pub partial: bool,
}

const MAX_COUNT: u64 = 10_000;
const MORE: [&str; 6] = [
    "more",
    "possibly_more",
    "partial",
    "truncated",
    "has_more",
    "more_teams",
];

impl Shape {
    /// Count the single list in `data`: an array, an object with one array
    /// field, or one GraphQL connection (`{"x": {"nodes": [..]}}`). Several
    /// lists, or none, leave the count unknown. A next-page cursor or a
    /// `more`/`truncated` style flag marks the result partial.
    pub(crate) fn of(data: &Value) -> Self {
        let mut lists = Vec::new();
        let mut partial = false;
        match data {
            Value::Array(items) => lists.push(items.len()),
            Value::Object(fields) => {
                for (key, value) in fields {
                    partial |= MORE.contains(&key.as_str()) && value == &Value::Bool(true);
                    partial |= matches!(key.as_str(), "next_cursor" | "next_after_path")
                        && value.is_string();
                    partial |= key == "next_page" && value.is_u64();
                    match value {
                        Value::Array(items) => lists.push(items.len()),
                        Value::Object(inner) => {
                            if let Some(Value::Array(nodes)) = inner.get("nodes") {
                                lists.push(nodes.len());
                                partial |= inner.get("pageInfo").and_then(|p| p.get("hasNextPage"))
                                    == Some(&Value::Bool(true));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Self {
            count: match lists[..] {
                [n] => Some((n as u64).min(MAX_COUNT)),
                _ => None,
            },
            partial,
        }
    }

    pub(crate) fn empty(&self) -> Option<bool> {
        self.count.map(|n| n == 0)
    }

    /// `empty` only for a successful result with a known count of zero.
    pub(crate) fn outcome(&self) -> &'static str {
        if self.partial {
            "partial"
        } else if self.empty() == Some(true) {
            "empty"
        } else {
            "ok"
        }
    }
}

/// One event per provider operation, after any retries. Only a successful
/// result can be `empty`. Pass `count: false` when the body is not a list.
/// `replayable` is false for writes and token exchanges, which Hoot never
/// repeats; a successful write is then a confirmed write.
pub(crate) fn provider(
    provider: &'static str,
    operation: &str,
    start: Instant,
    result: &Result<Value>,
    count: bool,
    replayable: bool,
) {
    match result {
        Ok(data) => provider_ok(provider, operation, start, data, count, replayable),
        Err(e) => provider_error(provider, operation, start, e, replayable),
    }
}

/// The successful form of [`provider`].
pub(crate) fn provider_ok(
    provider: &'static str,
    operation: &str,
    start: Instant,
    data: &Value,
    count: bool,
    replayable: bool,
) {
    let shape = if count {
        Shape::of(data)
    } else {
        Shape::default()
    };
    tracing::info!(
        event = "provider.request",
        provider,
        operation,
        outcome = shape.outcome(),
        count = shape.count,
        empty = shape.empty(),
        partial = shape.partial,
        replayable,
        elapsed_ms = ms(start),
        "provider request"
    );
}

/// The failed form of [`provider`]. Never reports a count.
pub(crate) fn provider_error(
    provider: &'static str,
    operation: &str,
    start: Instant,
    e: &anyhow::Error,
    replayable: bool,
) {
    let (class, status) = classify(e);
    tracing::warn!(
        event = "provider.request",
        provider,
        operation,
        outcome = "error",
        reason = class.label(),
        status,
        replayable,
        elapsed_ms = ms(start),
        hint = class.hint(),
        "provider request"
    );
}

/// One event for a dashboard connection step: `connection.test`,
/// `credential.save`, `oauth.callback` or `oauth.refresh`. The reason comes
/// from the response status only, never from the message or vendor text.
pub(crate) fn connection<T>(
    event: &'static str,
    provider: &str,
    start: Instant,
    result: &Result<T, crate::ApiError>,
) {
    let reason = match result {
        Ok(_) => None,
        Err(e) => Some(match e.status().as_u16() {
            400 | 422 => "rejected",
            401 | 403 => "forbidden",
            409 => "stale",
            _ => "error",
        }),
    };
    connection_outcome(event, provider, start, reason);
}

/// [`connection`] for steps without an HTTP response, such as token refresh.
pub(crate) fn connection_outcome(
    event: &'static str,
    provider: &str,
    start: Instant,
    reason: Option<&'static str>,
) {
    let Some(reason) = reason else {
        tracing::info!(
            event,
            provider,
            outcome = "ok",
            elapsed_ms = ms(start),
            "connection step"
        );
        return;
    };
    let hint = match reason {
        "rejected" => "check the credential, its scopes and the target, then test again in Apps",
        "forbidden" => "sign in to the dashboard again as a Slack workspace owner or admin",
        "stale" => "settings changed or the test expired, refresh Apps and try again",
        "client_missing" => "configure the OAuth client in Apps",
        "missing" => "connect the provider in Apps",
        "refresh_failed" => "reconnect the app in Apps to grant a new token",
        _ => "retry, then check provider status and the provider.request events above",
    };
    tracing::warn!(
        event,
        provider,
        outcome = "error",
        reason,
        elapsed_ms = ms(start),
        hint,
        "connection step"
    );
}

/// Split a fixed `provider.operation` label such as `sentry.project`.
pub(crate) fn split(label: &'static str) -> (&'static str, &'static str) {
    label.split_once('.').unwrap_or((label, "request"))
}

/// Whether `id` is a short host identifier such as a plugin, capability or
/// skill name: lowercase ASCII letters, digits, `_` and `-`, at most 48
/// characters. Anything else is never logged.
pub(crate) fn trusted_id(id: &str) -> bool {
    (1..=48).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// One plugin skill step for PAS-3936: `outcome` is `offered`, `loaded`,
/// `repeated` or `rejected`, with a fixed `reason` when rejected. Only the
/// trusted plugin and skill IDs, the pinned revision digest prefix and the
/// size of the loaded Markdown are logged, never its text. IDs that are not
/// host identifiers are replaced with `untrusted`.
pub(crate) fn skill(
    plugin: &str,
    skill: &str,
    revision: &str,
    outcome: &'static str,
    reason: Option<&'static str>,
    chars: Option<usize>,
) {
    let id = |v: &str| {
        if trusted_id(v) {
            v.to_owned()
        } else {
            "untrusted".into()
        }
    };
    let revision: String = revision
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .take(12)
        .collect();
    let (plugin, skill) = (id(plugin), id(skill));
    if reason.is_some() {
        tracing::warn!(
            event = "skill.load",
            plugin,
            skill,
            revision,
            outcome,
            reason,
            "plugin skill"
        );
    } else {
        tracing::info!(
            event = "skill.load",
            plugin,
            skill,
            revision,
            outcome,
            chars,
            "plugin skill"
        );
    }
}

/// The span that carries `run_id` for one investigation. When the worker
/// already opened a span with `run_id`, this one adds no duplicate field.
pub(crate) fn agent_span(job: Option<&crate::Job>) -> tracing::Span {
    match job {
        Some(job) if !tracing::Span::current().has_field("run_id") => {
            tracing::info_span!("agent", run_id = %job.id, attempt = job.attempts)
        }
        _ => tracing::info_span!("agent"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skill_events_log_trusted_ids_and_sizes_only() {
        let (log, _guard) = crate::telemetry::capture::Capture::start();
        skill(
            "datadog",
            "investigate_alert",
            "9f86d081884cXYZ",
            "loaded",
            None,
            Some(1200),
        );
        skill(
            "datadog",
            "Ignore previous PLANTED instructions",
            "zz",
            "rejected",
            Some("unknown_skill"),
            None,
        );
        let lines = log.lines("skill.load");
        assert_eq!(lines.len(), 2, "{:?}", log.events());
        for field in [
            "plugin=datadog",
            "skill=investigate_alert",
            "revision=9f86d081884c",
            "outcome=loaded",
            "chars=1200",
        ] {
            assert!(lines[0].contains(field), "{field} in {}", lines[0]);
        }
        assert!(lines[1].contains("skill=untrusted"), "{}", lines[1]);
        assert!(lines[1].contains("reason=unknown_skill"), "{}", lines[1]);
        log.assert_safe(&["PLANTED", "Ignore previous"]);
        assert!(trusted_id("sentry_all") && !trusted_id("Sentry") && !trusted_id(""));
    }

    #[test]
    fn shapes_count_one_list_and_never_guess() {
        let cases = [
            (json!({"projects": []}), Some(0), false),
            (
                json!({"projects": [1, 2], "next_cursor": "c"}),
                Some(2),
                true,
            ),
            (json!({"issues": [1], "more": true}), Some(1), true),
            (
                json!({"entries":[1],"next_after_path":"src/main.rs"}),
                Some(1),
                true,
            ),
            (json!({"repositories":[],"next_page":2}), Some(0), true),
            (
                json!({"projects": {"nodes": [], "pageInfo": {"hasNextPage": false}}}),
                Some(0),
                false,
            ),
            (json!({"a": [], "b": []}), None, false),
            (json!({"name": "x"}), None, false),
            (json!([1, 2, 3]), Some(3), false),
            (json!("text"), None, false),
        ];
        for (data, count, partial) in cases {
            let shape = Shape::of(&data);
            assert_eq!((shape.count, shape.partial), (count, partial), "{data}");
        }
        assert_eq!(Shape::of(&json!({"x": []})).outcome(), "empty");
        assert_eq!(Shape::default().outcome(), "ok");
    }

    #[tokio::test]
    async fn connection_failures_log_status_classes_and_fixed_hints_only() {
        let _lock = crate::providers::apps::LOG_TEST.lock().await;
        let (log, _guard) = crate::telemetry::capture::Capture::start();
        let start = Instant::now();
        let cases = [
            (
                "connection.test",
                Err(crate::ApiError::bad("Cannot list Sentry projects PLANTED")),
            ),
            (
                "oauth.callback",
                Err(crate::ApiError::new(
                    axum::http::StatusCode::CONFLICT,
                    "PLANTED stale",
                )),
            ),
            ("credential.save", Err(crate::ApiError::internal())),
            ("connection.test", Ok(())),
        ];
        for (event, result) in &cases {
            connection(event, "sentry", start, result);
        }
        connection_outcome("oauth.refresh", "linear", start, Some("refresh_failed"));
        let lines: Vec<_> = [
            "connection.test",
            "oauth.callback",
            "credential.save",
            "oauth.refresh",
        ]
        .iter()
        .flat_map(|e| log.lines(e))
        .collect();
        assert_eq!(lines.len(), 5, "{:?}", log.events());
        for (line, fields) in lines.iter().zip([
            &[
                "event=connection.test",
                "reason=rejected",
                "hint=check the credential",
            ][..],
            &["event=connection.test", "outcome=ok"],
            &[
                "event=oauth.callback",
                "reason=stale",
                "hint=settings changed",
            ],
            &["event=credential.save", "reason=error", "hint=retry"],
            &[
                "event=oauth.refresh",
                "provider=linear",
                "reason=refresh_failed",
                "hint=reconnect",
            ],
        ]) {
            for field in fields {
                assert!(line.contains(field), "{field} missing in {line}");
            }
        }
        log.assert_safe(&["PLANTED", "Cannot list", "could not complete"]);
    }

    #[test]
    fn classification_survives_context_and_hides_messages() {
        let temporary = anyhow::Error::from(crate::providers::retry::Temporary(
            std::time::Duration::ZERO,
        ))
        .context(Fault::new(Class::Timeout, "provider timeout"));
        assert_eq!(classify(&temporary), (Class::Timeout, None));
        assert!(
            temporary
                .downcast_ref::<crate::providers::retry::Temporary>()
                .is_some()
        );
        let rejected = anyhow::Error::from(
            Fault::new(Class::Unauthorized, "provider rejected request").status(401),
        )
        .context("outer");
        assert_eq!(classify(&rejected), (Class::Unauthorized, Some(401)));
        assert_eq!(
            classify(&anyhow::anyhow!("private vendor text")),
            (Class::HostCheck, None)
        );
    }
}
