pub(crate) const ANSWER_BYTES: usize = 64 * 1024;

use anyhow::{Context, Result, ensure};
use std::time::Duration;

pub(crate) const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);
pub(crate) const UNBOUNDED: usize = u32::MAX as usize;

/// What the operator fixes for the installation.
#[derive(Clone, Copy)]
pub struct Policy {
    pub(crate) message_bytes: usize,
    pub(crate) chat_timeout: Duration,
    bytes: usize,
    context: usize,
    /// The most one generated image may cost, in micro-USD.
    image_micros: usize,
    /// Images one channel may ask for in any 24 hours.
    images_per_day: usize,
    actor_runs: usize,
    channel_runs: usize,
}

/// The budget of one run. Money and time are the limits a person sees.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct Limits {
    pub micros: u64,
    pub duration: Duration,
    pub calls: usize,
    pub attempts: usize,
    pub chat_timeout: Duration,
    pub bytes: usize,
    pub context: usize,
    pub model_output: u64,
    #[serde(skip)]
    pub price_nanos: Option<[u64; 2]>,
    /// The selected model accepts `tool_choice`.
    pub tool_choice: bool,
    #[serde(skip)]
    pub vision: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self::load(|_| None).unwrap()
    }
}

impl Policy {
    /// Open runs one member and one channel may hold at admission, in that
    /// order. PostgreSQL counts them, so every replica must use the same values.
    pub(crate) fn open_runs(self) -> (i64, i64) {
        (self.actor_runs as i64, self.channel_runs as i64)
    }

    /// The price cap for one generated image, in micro-USD.
    pub(crate) fn image_price_cap(self) -> u64 {
        self.image_micros as u64
    }

    /// Paid image requests one channel may make in any 24 hours.
    pub(crate) fn images_per_day(self) -> i64 {
        self.images_per_day as i64
    }

    pub(crate) fn accepts(self, text: &str) -> bool {
        text.len() <= self.message_bytes
    }

    pub fn from_env() -> Result<Self> {
        Self::load(|name| std::env::var_os(name).map(|s| s.to_string_lossy().into_owned()))
    }

    pub(crate) fn load(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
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
        let policy = Self {
            image_micros: setting("HOOT_IMAGE_MICRO_USD", 100_000, 1_000, 1_000_000)?,
            images_per_day: setting("HOOT_IMAGES_PER_CHANNEL_DAY", 20, 1, 1_000)?,
            message_bytes: setting("HOOT_SLACK_MESSAGE_BYTES", 6000, 1, 40000)?,
            chat_timeout: Duration::from_secs(
                setting("HOOT_PROVIDER_TIMEOUT_SECS", 600, 5, 3600)? as u64
            ),
            bytes: setting("HOOT_MAX_REQUEST_BYTES", usize::MAX, 8192, usize::MAX)?,
            context: setting("HOOT_CONTEXT_TOKENS", 1048576, 4096, 1048576)?,
            actor_runs: setting("HOOT_MEMBER_OPEN_RUNS", 8, 1, 1000)?,
            channel_runs: setting("HOOT_CHANNEL_OPEN_RUNS", 24, 1, 1000)?,
        };
        ensure!(
            policy.channel_runs >= policy.actor_runs,
            "HOOT_CHANNEL_OPEN_RUNS must not be below HOOT_MEMBER_OPEN_RUNS"
        );
        Ok(policy)
    }

    pub(crate) fn run(self) -> Limits {
        Limits {
            micros: u64::MAX,
            duration: LONGEST,
            calls: UNBOUNDED,
            attempts: UNBOUNDED,
            chat_timeout: self.chat_timeout,
            bytes: self.bytes,
            context: self.context,
            model_output: u64::MAX,
            price_nanos: None,
            tool_choice: true,
            vision: false,
        }
    }
}

#[cfg(test)]
impl Limits {
    pub(crate) fn capped(self) -> Self {
        Self {
            micros: 1_000_000_000,
            duration: Duration::from_secs(900),
            calls: 200,
            attempts: 201,
            ..self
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
        assert_eq!(policy.run().micros, Policy::default().run().micros);
    }

    #[test]
    fn open_run_budgets_default_and_override() {
        assert_eq!(Policy::default().open_runs(), (8, 24));
        let policy = Policy::load(|k| match k {
            "HOOT_MEMBER_OPEN_RUNS" => Some("2".into()),
            "HOOT_CHANNEL_OPEN_RUNS" => Some("3".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(policy.open_runs(), (2, 3));
    }

    #[test]
    fn startup_validation() {
        let policy =
            Policy::load(|k| (k == "HOOT_PROVIDER_TIMEOUT_SECS").then(|| "45".into())).unwrap();
        assert_eq!(policy.run().chat_timeout, Duration::from_secs(45));
        assert!(Policy::default().run().duration <= LONGEST);
        for (key, value) in [
            ("HOOT_SLACK_MESSAGE_BYTES", "40001"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", "4"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", "3601"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", "45s"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", ""),
            ("HOOT_MAX_REQUEST_BYTES", "bad"),
            ("HOOT_MEMBER_OPEN_RUNS", "0"),
            ("HOOT_MEMBER_OPEN_RUNS", "25"),
            ("HOOT_CHANNEL_OPEN_RUNS", "7"),
            ("HOOT_CHANNEL_OPEN_RUNS", "1001"),
        ] {
            assert!(Policy::load(|k| (k == key).then(|| value.into())).is_err());
        }
    }

    #[test]
    fn requests_are_bounded_only_by_the_model_window() {
        let policy = Policy::load(|_| None).unwrap();
        assert_eq!(policy.run().bytes, usize::MAX);
    }
}
