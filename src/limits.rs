pub(crate) const ANSWER_BYTES: usize = 64 * 1024;

use anyhow::{Context, Result, ensure};
use std::time::Duration;

#[derive(Clone, Copy)]
pub struct Policy {
    pub(crate) message_bytes: usize,
    calls: usize,
    reads: usize,
    local: usize,
    seconds: usize,
    bytes: usize,
    context: usize,
    tokens: usize,
    micros: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub calls: usize,
    pub reads: usize,
    pub local: usize,
    pub duration: Duration,
    pub bytes: usize,
    pub context: usize,
    pub tokens: usize,
    pub micros: u64,
    pub attempts: usize,
    pub final_tokens: u64,
    pub model_output: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self::load(|_| None).unwrap()
    }
}

impl Policy {
    pub(crate) fn accepts(self, text: &str) -> bool {
        text.len() <= self.message_bytes
    }

    pub fn from_env() -> Result<Self> {
        Self::load(|name| std::env::var_os(name).map(|s| s.to_string_lossy().into_owned()))
    }

    fn load(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let setting = |name, default, min, max| -> Result<usize> {
            let Some(raw) = get(name) else {
                return Ok(default);
            };
            let n = raw
                .parse::<usize>()
                .with_context(|| format!("Invalid {name}"))?;
            ensure!((min..=max).contains(&n), "{name} outside supported range");
            Ok(n)
        };
        let calls = setting("HOOT_MAX_TOOL_CALLS", 50, 1, 50)?;
        let policy = Self {
            message_bytes: setting("HOOT_SLACK_MESSAGE_BYTES", 6000, 1, 40000)?,
            calls,
            reads: setting("HOOT_MAX_PROVIDER_READS", calls, 1, calls)?,
            local: setting("HOOT_MAX_LOCAL_CALLS", calls.min(8), 1, calls)?,
            seconds: setting("HOOT_RUN_DEADLINE_SECS", 480, 20, 480)?,
            bytes: setting("HOOT_MAX_REQUEST_BYTES", 524288, 8192, 524288)?,
            context: setting("HOOT_CONTEXT_TOKENS", 1048576, 4096, 1048576)?,
            tokens: setting("HOOT_RUN_TOKENS", 1_000_000, 8192, 10_000_000)?,
            micros: setting("HOOT_RUN_MICRO_USD", 5_040_000, 1_440_000, 36_720_000)?,
        };
        ensure!(
            policy.tokens >= 2 * policy.context.min(65536 + 1800).min(policy.bytes + 2056),
            "HOOT_RUN_TOKENS must cover exploration and synthesis"
        );
        Ok(policy)
    }

    pub(crate) fn resolve(self, text: &str) -> Limits {
        let lower = text.to_ascii_lowercase();
        let has = |markers: &[&str]| markers.iter().any(|m| lower.contains(m));
        let sources = crate::plugins::BUNDLES
            .iter()
            .filter(|(id, _)| lower.contains(*id))
            .count();
        let (calls, seconds, bytes, final_tokens) = if has(&[
            "deep dive",
            "deep-dive",
            "deeply investigate",
            "comprehensive investigation",
            "exhaustive",
        ]) || sources >= 3
        {
            (50, 480, 512 * 1024, 5000)
        } else if sources >= 2
            || has(&[
                "investigat",
                "root cause",
                "incident",
                "correlate",
                "compare",
                "diagnose",
                "outage",
                "analyz",
                "analyse",
                "why did",
                "trace the",
            ])
        {
            (25, 180, 256 * 1024, 1800)
        } else {
            (10, 60, 64 * 1024, 1800)
        };
        let calls = self.calls.min(calls);
        Limits {
            calls,
            reads: self.reads.min(calls),
            local: self.local.min(calls),
            duration: Duration::from_secs(self.seconds.min(seconds) as u64),
            bytes: self.bytes.min(bytes),
            context: self.context,
            tokens: self.tokens,
            micros: self.micros as u64,
            attempts: calls + 1,
            final_tokens,
            model_output: u64::MAX,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slack_limit_counts_utf8_without_raising_spend() {
        let policy =
            Policy::load(|k| (k == "HOOT_SLACK_MESSAGE_BYTES").then(|| "40000".into())).unwrap();
        let text = "🦉".repeat(10_000);
        assert!(policy.accepts(&text));
        assert!(!policy.accepts(&(text.clone() + "!")));
        assert!(!Policy::default().accepts(&text));
        assert_eq!(
            policy.resolve(&text).micros,
            Policy::default().resolve(&text).micros
        );
    }
    #[test]
    fn intent_and_startup_validation() {
        for (text, calls, seconds) in [
            ("hello", 10, 60),
            ("compare Sentry and GitHub", 25, 180),
            ("deep dive", 50, 480),
        ] {
            let l = Policy::default().resolve(text);
            assert_eq!(
                (l.calls, l.duration.as_secs(), l.attempts),
                (calls, seconds, calls + 1)
            );
        }
        for (key, value) in [
            ("HOOT_MAX_TOOL_CALLS", "51"),
            ("HOOT_SLACK_MESSAGE_BYTES", "40001"),
            ("HOOT_RUN_DEADLINE_SECS", "0"),
            ("HOOT_RUN_TOKENS", "8192"),
            ("HOOT_MAX_REQUEST_BYTES", "bad"),
            ("HOOT_RUN_MICRO_USD", "1"),
        ] {
            assert!(Policy::load(|k| (k == key).then(|| value.into())).is_err());
        }
        assert!(
            Policy::load(|k| match k {
                "HOOT_MAX_TOOL_CALLS" => Some("4".into()),
                "HOOT_MAX_LOCAL_CALLS" => Some("5".into()),
                _ => None,
            })
            .is_err()
        );
    }
}
