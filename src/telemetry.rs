//! Operator tracing for systemd and journald. Every event names a stable
//! `event` and carries only identifiers, counters and fixed reasons. Message
//! text, answers, prompts, tokens, headers, URLs, SQL parameters and error
//! strings from other crates never reach the log at any level.
use std::{
    collections::HashMap,
    io::IsTerminal,
    str::FromStr,
    sync::{LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};

use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;

/// Field names allowed on Hoot events and spans. docs/installation.md lists them
/// for operators. A test checks that the instrumented paths use no others.
pub const FIELDS: &[&str] = &[
    "message",
    "event",
    "instance",
    "run_id",
    "event_ref",
    "channel",
    "ts",
    "stage",
    "outcome",
    "reason",
    "upstream",
    "cause",
    "rule",
    "code",
    "status",
    "transport",
    "operation",
    "elapsed_ms",
    "attempt",
    "delay_ms",
    "api_ms",
    "claim_source",
    "reply_mode",
    "mention",
    "chars",
    "bytes",
    "bytes_left",
    "before",
    "after",
    "clipped",
    "dropped",
    "pressure",
    "truncated",
    "suppressed",
    "count",
    "command",
    "version",
    "log_filter",
    "address",
    "workers",
    "revision",
    // Agent, plugin, provider and connection events (src/diag.rs).
    "provider",
    "plugin",
    "tool",
    "tools",
    "model",
    "phase",
    "output_cap",
    "previous_output_cap",
    "gates",
    "turn",
    "tools_offered",
    "tool_calls",
    "rounds",
    "finish",
    "unavailable",
    "empty",
    "partial",
    "replayable",
    "decision",
    "limit",
    "hint",
    "input",
    "output",
    "cost",
    "estimated",
    // Host-generated billing UUID and micro-USD amounts only.
    "dispatch",
    "reserved",
    "actual",
    // Investigation budgets, corrections and plugin skills.
    "requests",
    "invalid_calls",
    "corrections",
    "used",
    "max",
    "skill",
];

/// Hoot-only level filter. Framework targets stay off because their
/// diagnostics can contain model-supplied call IDs and tool errors.
pub const LOG_ENV: &str = "HOOT_LOG";
/// Optional stable name for this replica. Defaults to `<hostname>-<pid>`.
pub const INSTANCE_ENV: &str = "HOOT_INSTANCE";
const DEFAULT_FILTER: &str = "hoot=info";

/// Parse `HOOT_LOG`. A bare level applies to all of Hoot. A comma-separated
/// list can also set `hoot::<module>=<level>`. Other crates cannot be enabled.
pub fn filter(spec: Option<&str>) -> Result<(Targets, String), &'static str> {
    let spec = spec.map(str::trim).filter(|s| !s.is_empty());
    let Some(spec) = spec else {
        return Ok((
            Targets::new().with_target("hoot", LevelFilter::INFO),
            DEFAULT_FILTER.into(),
        ));
    };
    let mut targets = Targets::new();
    let mut effective = Vec::new();
    let mut root = false;
    for part in spec.split(',').map(str::trim) {
        let (target, level) = part.split_once('=').unwrap_or(("hoot", part));
        let (target, level) = (target.trim(), level.trim());
        let module_ok = target == "hoot"
            || target.strip_prefix("hoot::").is_some_and(|rest| {
                !rest.is_empty()
                    && rest.split("::").all(|p| {
                        !p.is_empty()
                            && p.bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    })
            });
        if !module_ok {
            return Err("HOOT_LOG accepts only hoot or hoot::<module> targets");
        }
        let level = LevelFilter::from_str(&level.to_ascii_lowercase())
            .map_err(|_| "HOOT_LOG level must be off, error, warn, info, debug or trace")?;
        root |= target == "hoot";
        targets = targets.with_target(target, level);
        effective.push(format!(
            "{target}={}",
            level.to_string().to_ascii_lowercase()
        ));
    }
    if !root {
        // Keep the default for the rest of Hoot when only one module is raised.
        targets = targets.with_target("hoot", LevelFilter::INFO);
        effective.insert(0, DEFAULT_FILTER.into());
    }
    Ok((targets, effective.join(",")))
}

fn clean(name: &str) -> Option<String> {
    let name: String = name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(64)
        .collect();
    (!name.is_empty()).then_some(name)
}

pub(crate) fn instance_name(explicit: Option<&str>, host: Option<&str>, pid: u32) -> String {
    explicit.and_then(clean).unwrap_or_else(|| {
        let host = host.and_then(clean).unwrap_or_else(|| "hoot".into());
        format!("{host}-{pid}")
    })
}

/// The name that identifies this process in every log line.
pub fn instance() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok());
        instance_name(
            std::env::var(INSTANCE_ENV).ok().as_deref(),
            host.as_deref(),
            std::process::id(),
        )
    })
}

pub(crate) fn effective_filter() -> (Targets, String, Option<&'static str>) {
    let spec = std::env::var(LOG_ENV).ok();
    match filter(spec.as_deref()) {
        Ok((targets, effective)) => (targets, effective, None),
        Err(problem) => {
            let (targets, effective) = filter(None).expect("default filter");
            (targets, effective, Some(problem))
        }
    }
}

/// Install the stdout subscriber. Under systemd, journald adds timestamps
/// and colours are off. Returns the effective filter for the startup event.
pub fn init() -> String {
    use tracing_subscriber::prelude::*;
    let (targets, effective, invalid) = effective_filter();
    let journal = std::env::var_os("JOURNAL_STREAM").is_some();
    let ansi = !journal && std::io::stdout().is_terminal();
    let plain = journal.then(|| {
        tracing_subscriber::fmt::layer()
            .with_target(false)
            .with_ansi(false)
            .without_time()
    });
    let timed = (!journal).then(|| {
        tracing_subscriber::fmt::layer()
            .with_target(false)
            .with_ansi(ansi)
    });
    tracing_subscriber::registry()
        .with(targets)
        .with(plain)
        .with(timed)
        .init();
    if let Some(cause) = invalid {
        tracing::warn!(
            event = "startup.log_filter",
            outcome = "ignored",
            cause,
            log_filter = %effective,
            "invalid HOOT_LOG, using the default filter"
        );
    }
    effective
}

/// The root span for one process. Error level keeps it on at every filter.
pub fn root() -> tracing::Span {
    tracing::error_span!("hoot", instance = %instance())
}

/// The span for one claimed attempt. Every Hoot event inside, including
/// provider and Rig events, inherits the run ID.
pub fn run_span(job: &crate::Job) -> tracing::Span {
    tracing::error_span!(
        "run",
        run_id = %job.id,
        stage = %job.stage.as_str(),
        attempt = job.attempts
    )
}

/// A short reference that users can quote. It is a prefix of the run ID,
/// so `journalctl --grep 'run_id=<ref>'` finds the run.
pub fn reference(id: uuid::Uuid) -> String {
    id.simple().to_string()[..8].to_owned()
}

pub fn ms(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// A safe description of an error: a fixed reason, the outermost message
/// when it is a string literal in our code, and a status or SQLSTATE.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cause {
    pub reason: &'static str,
    pub detail: Option<&'static str>,
    pub code: Option<String>,
}

fn sqlstate(code: &str) -> Option<String> {
    (code.len() == 5
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
    .then(|| code.into())
}

pub(crate) fn database(error: &sqlx::Error) -> (&'static str, Option<String>) {
    use sqlx::Error::*;
    match error {
        PoolTimedOut => ("database_pool_timeout", None),
        PoolClosed => ("database_pool_closed", None),
        Io(_) | Tls(_) => ("database_unreachable", None),
        Configuration(_) => ("database_configuration", None),
        RowNotFound => ("database_row_missing", None),
        Database(e) => {
            let code = e.code().and_then(|c| sqlstate(&c));
            let reason = match code.as_deref() {
                Some("42501") => "database_permission",
                Some("42P01" | "42703" | "42883") => "database_schema",
                Some("40001" | "40P01") => "database_conflict",
                Some(c) if c.starts_with("08") || c.starts_with("57") => "database_unreachable",
                _ => "database_error",
            };
            (reason, code)
        }
        Migrate(_) => ("migration", None),
        _ => ("database_protocol", None),
    }
}

/// Classify an error without formatting it. Formatted messages and foreign
/// Display output are never read because they can carry URLs or values.
pub fn cause(error: &anyhow::Error) -> Cause {
    let mut cause = Cause {
        reason: "error",
        detail: error.downcast_ref::<&'static str>().copied(),
        code: None,
    };
    for e in error.chain() {
        if let Some(e) = e.downcast_ref::<sqlx::Error>() {
            (cause.reason, cause.code) = database(e);
        } else if let Some(e) = e.downcast_ref::<sqlx::migrate::MigrateError>() {
            use sqlx::migrate::MigrateError::*;
            cause.reason = "migration";
            match e {
                VersionMissing(v) | VersionMismatch(v) | VersionNotPresent(v) | Dirty(v) => {
                    cause.code = Some(v.to_string())
                }
                Execute(e) | ExecuteMigration(e, _) => cause.code = database(e).1,
                _ => {}
            }
        } else if e.is::<tokio::time::error::Elapsed>() {
            cause.reason = "timeout";
        } else if let Some(e) = e.downcast_ref::<reqwest::Error>() {
            cause.reason = if e.is_timeout() {
                "http_timeout"
            } else if e.is_connect() {
                "http_connect"
            } else if e.is_status() {
                "http_status"
            } else {
                "http"
            };
            cause.code = e.status().map(|s| s.as_u16().to_string());
        } else if e.is::<serde_json::Error>() {
            cause.reason = "invalid_json";
        } else if let Some(e) = e.downcast_ref::<std::io::Error>() {
            cause.reason = "io";
            cause.code = Some(format!("{:?}", e.kind()));
        } else {
            continue;
        }
        break;
    }
    cause
}

/// A one-line summary for the CLI's stderr. Hoot's own messages, which name
/// settings such as missing variables, are kept. Foreign errors become the
/// classified reason, since their Display output is unchecked.
pub fn summary(error: &anyhow::Error) -> String {
    if let Some(text) = error.downcast_ref::<&'static str>() {
        return (*text).into();
    }
    if let Some(text) = error.downcast_ref::<String>() {
        return text.clone();
    }
    let c = cause(error);
    match c.code {
        Some(code) => format!("{} ({code})", c.reason),
        None => c.reason.into(),
    }
}

/// Only Slack's documented snake_case error codes reach the log.
pub fn slack_code(value: &serde_json::Value) -> Option<&str> {
    value["error"].as_str().filter(|code| {
        (1..=64).contains(&code.len())
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    })
}

/// Logs a repeated failure once, then at most once per interval with the
/// number of suppressed repeats.
pub struct Throttle {
    gap: Duration,
    seen: Mutex<HashMap<&'static str, (Instant, u64)>>,
}

impl Throttle {
    pub fn new(gap: Duration) -> Self {
        Self {
            gap,
            seen: Mutex::new(HashMap::new()),
        }
    }

    pub fn allow(&self, key: &'static str) -> Option<u64> {
        self.allow_at(key, Instant::now())
    }

    fn allow_at(&self, key: &'static str, now: Instant) -> Option<u64> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        match seen.get_mut(key) {
            Some((last, suppressed)) if now.duration_since(*last) < self.gap => {
                *suppressed += 1;
                None
            }
            Some((last, suppressed)) => {
                *last = now;
                Some(std::mem::take(suppressed))
            }
            None => {
                seen.insert(key, (now, 0));
                Some(0)
            }
        }
    }

    /// Forget a key after recovery, so the next failure is logged at once.
    pub fn reset(&self, key: &'static str) {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

/// Shared limiter for background loops that retry every few seconds.
pub static NOISE: LazyLock<Throttle> = LazyLock::new(|| Throttle::new(Duration::from_secs(60)));

#[cfg(test)]
pub(crate) mod capture {
    //! Records every Hoot event with the fields of its enclosing spans.
    use std::{
        collections::BTreeMap,
        fmt::Debug,
        sync::{Arc, Mutex},
    };
    use tracing::{
        Subscriber,
        field::{Field, Visit},
        span,
    };
    use tracing_subscriber::{layer::Context, prelude::*, registry::LookupSpan};

    pub type Fields = BTreeMap<String, String>;

    #[derive(Clone, Default)]
    pub struct Capture(Arc<Mutex<Vec<Fields>>>);

    struct Collect<'a>(&'a mut Fields);
    impl Visit for Collect<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            self.0.insert(field.name().into(), format!("{value:?}"));
        }
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().into(), value.into());
        }
    }
    struct SpanFields(Fields);

    impl<S: Subscriber + for<'a> LookupSpan<'a>> tracing_subscriber::Layer<S> for Capture {
        fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
            let mut fields = Fields::new();
            attrs.record(&mut Collect(&mut fields));
            if let Some(span) = ctx.span(id) {
                span.extensions_mut().insert(SpanFields(fields));
            }
        }
        fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
            if !event.metadata().target().starts_with("hoot") {
                return;
            }
            let mut fields = Fields::new();
            if let Some(scope) = ctx.event_scope(event) {
                for span in scope.from_root() {
                    if let Some(SpanFields(f)) = span.extensions().get::<SpanFields>() {
                        fields.extend(f.iter().map(|(k, v)| (format!("span.{k}"), v.clone())));
                    }
                }
            }
            event.record(&mut Collect(&mut fields));
            fields.insert("level".into(), event.metadata().level().to_string());
            fields.insert("target".into(), event.metadata().target().into());
            self.0.lock().unwrap().push(fields);
        }
    }

    thread_local! {
        static CURRENT: std::cell::RefCell<Option<Capture>> = const { std::cell::RefCell::new(None) };
    }

    /// Forwards to the capture of the emitting thread, if any.
    struct Route;

    impl<S: Subscriber + for<'a> LookupSpan<'a>> tracing_subscriber::Layer<S> for Route {
        fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
            // Span fields are recorded for every thread, so a span created
            // before a capture starts still labels its events.
            Capture::default().on_new_span(attrs, id, ctx);
        }
        fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
            if let Some(capture) = CURRENT.with(|c| c.borrow().clone()) {
                capture.on_event(event, ctx);
            }
        }
    }

    /// Ends a capture on drop.
    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            CURRENT.with(|c| c.borrow_mut().take());
        }
    }

    impl Capture {
        /// Capture events emitted on the current thread. Use a current-thread
        /// runtime. One process-wide subscriber avoids the callsite interest
        /// races that thread-local subscribers have when tests run in parallel.
        pub fn start() -> (Self, Guard) {
            static INSTALL: std::sync::Once = std::sync::Once::new();
            INSTALL.call_once(|| {
                let hoot = tracing_subscriber::filter::Targets::new()
                    .with_target("hoot", tracing::level_filters::LevelFilter::TRACE);
                let _ = tracing::subscriber::set_global_default(
                    tracing_subscriber::registry().with(Route.with_filter(hoot)),
                );
            });
            let capture = Self::default();
            CURRENT.with(|c| *c.borrow_mut() = Some(capture.clone()));
            (capture, Guard)
        }
        pub fn events(&self) -> Vec<Fields> {
            self.0.lock().unwrap().clone()
        }
        /// Each event named `name` as one `key=value` line, for assertions.
        pub fn lines(&self, name: &str) -> Vec<String> {
            self.named(name)
                .iter()
                .map(|e| {
                    e.iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        }
        pub fn named(&self, name: &str) -> Vec<Fields> {
            self.events()
                .into_iter()
                .filter(|e| e.get("event").map(String::as_str) == Some(name))
                .collect()
        }
        /// No event contains any of `secrets`, and every event has a name
        /// and approved fields only.
        pub fn assert_safe(&self, secrets: &[&str]) {
            for event in self.events() {
                assert!(event.contains_key("event"), "unnamed event {event:?}");
                for (key, value) in &event {
                    let name = key.strip_prefix("span.").unwrap_or(key);
                    assert!(
                        matches!(name, "level" | "target") || super::FIELDS.contains(&name),
                        "unapproved field {key} in {event:?}"
                    );
                    for secret in secrets {
                        assert!(!value.contains(secret), "{secret} leaked in {event:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, anyhow};

    #[test]
    fn hoot_log_raises_only_hoot_targets() {
        let (targets, effective) = filter(None).unwrap();
        assert_eq!(effective, "hoot=info");
        assert!(targets.would_enable("hoot::queue", &tracing::Level::INFO));
        assert!(!targets.would_enable("hoot::queue", &tracing::Level::DEBUG));
        assert!(!targets.would_enable("rig", &tracing::Level::ERROR));

        let (targets, effective) = filter(Some("DEBUG")).unwrap();
        assert_eq!(effective, "hoot=debug");
        assert!(targets.would_enable("hoot::worker", &tracing::Level::DEBUG));
        assert!(!targets.would_enable("sqlx::query", &tracing::Level::ERROR));

        let (targets, effective) = filter(Some("hoot::slack=debug")).unwrap();
        assert_eq!(effective, "hoot=info,hoot::slack=debug");
        assert!(targets.would_enable("hoot::slack::socket", &tracing::Level::DEBUG));
        assert!(!targets.would_enable("hoot::queue", &tracing::Level::DEBUG));
        assert!(targets.would_enable("hoot::queue", &tracing::Level::INFO));

        for bad in [
            "rig=debug",
            "debug,reqwest=trace",
            "hooter=debug",
            "hoot::=debug",
            "hoot=loud",
            "hoot::Slack=debug",
            "hoot[span]=debug",
        ] {
            assert!(filter(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn instance_names_are_stable_and_cleaned() {
        assert_eq!(instance_name(Some("web-1"), Some("host"), 7), "web-1");
        assert_eq!(instance_name(Some("we b/1\n"), None, 7), "web1");
        assert_eq!(
            instance_name(Some("  "), Some("box.local\n"), 7),
            "box.local-7"
        );
        assert_eq!(instance_name(None, None, 9), "hoot-9");
        assert_eq!(instance_name(Some(&"x".repeat(99)), None, 1).len(), 64);
    }

    #[test]
    fn references_are_run_id_prefixes() {
        let id = uuid::Uuid::parse_str("1f3a9c2e-0000-4000-8000-000000000001").unwrap();
        assert_eq!(reference(id), "1f3a9c2e");
        assert!(id.to_string().starts_with(&reference(id)));
    }

    #[test]
    fn causes_keep_literals_and_classify_foreign_errors() {
        let literal = anyhow!("job lease lost");
        assert_eq!(cause(&literal).detail, Some("job lease lost"));
        let secret = "xoxb-private";
        let formatted = anyhow!("token {secret} rejected");
        assert_eq!(
            cause(&formatted),
            Cause {
                reason: "error",
                ..Cause::default()
            }
        );
        let context = Err::<(), _>(sqlx::Error::PoolTimedOut)
            .context("Cannot read migrations")
            .unwrap_err();
        assert_eq!(
            cause(&context),
            Cause {
                reason: "database_pool_timeout",
                detail: Some("Cannot read migrations"),
                code: None
            }
        );
        let io = anyhow::Error::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "https://private.example/?token=1",
        ));
        let io = cause(&io);
        assert_eq!(
            (io.reason, io.code.as_deref()),
            ("io", Some("ConnectionRefused"))
        );
        let json = anyhow::Error::from(serde_json::from_str::<u8>("private").unwrap_err());
        assert_eq!(cause(&json).reason, "invalid_json");
        let mismatch = anyhow::Error::from(sqlx::migrate::MigrateError::VersionMissing(12));
        assert_eq!(cause(&mismatch).code.as_deref(), Some("12"));
        assert_eq!(sqlstate("42501"), Some("42501".into()));
        assert_eq!(sqlstate("4250'; --"), None);
    }

    #[test]
    fn cli_summaries_keep_hoot_messages_only() {
        assert_eq!(
            summary(&anyhow!("Migration mismatch")),
            "Migration mismatch"
        );
        let name = "DATABASE_URL";
        assert_eq!(summary(&anyhow!("Missing {name}")), "Missing DATABASE_URL");
        let foreign = anyhow::Error::from(std::io::Error::other("postgres://user:pw@db"));
        assert_eq!(summary(&foreign), "io (Other)");
    }

    #[test]
    fn slack_codes_are_snake_case_only() {
        use serde_json::json;
        assert_eq!(
            slack_code(&json!({"error":"not_in_channel"})),
            Some("not_in_channel")
        );
        assert_eq!(slack_code(&json!({"error":"Bearer xoxb-1 bad"})), None);
        assert_eq!(slack_code(&json!({"ok":true})), None);
    }

    #[test]
    fn throttle_logs_first_then_counts_repeats() {
        let t = Throttle::new(Duration::from_secs(60));
        let start = Instant::now();
        assert_eq!(t.allow_at("k", start), Some(0));
        assert_eq!(t.allow_at("k", start + Duration::from_secs(1)), None);
        assert_eq!(t.allow_at("k", start + Duration::from_secs(2)), None);
        assert_eq!(t.allow_at("other", start), Some(0));
        assert_eq!(t.allow_at("k", start + Duration::from_secs(61)), Some(2));
        assert_eq!(t.allow_at("k", start + Duration::from_secs(62)), None);
        t.reset("k");
        assert_eq!(t.allow_at("k", start + Duration::from_secs(63)), Some(0));
    }
}
