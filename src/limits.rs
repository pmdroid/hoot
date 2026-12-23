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
    pub(crate) chat_timeout: Duration,
    bytes: usize,
    context: usize,
    tokens: usize,
    micros: usize,
    per_request: usize,
    /// The most one generated image may cost, in micro-USD.
    image_micros: usize,
    /// Images one channel may ask for in any 24 hours.
    images_per_day: usize,
    profiles: [[usize; 4]; 3],
    actor_runs: usize,
    channel_runs: usize,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct Limits {
    pub calls: usize,
    pub reads: usize,
    pub local: usize,
    pub duration: Duration,
    #[serde(default)]
    pub chat_timeout: Duration,
    pub bytes: usize,
    pub context: usize,
    pub tokens: usize,
    pub micros: u64,
    pub per_request: u64,
    pub attempts: usize,
    pub final_tokens: u64,
    pub model_output: u64,
    #[serde(skip)]
    pub price_nanos: Option<[u64; 2]>,
    /// The selected model accepts `tool_choice`.
    pub tool_choice: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self::load(|_| None).unwrap()
    }
}

impl Policy {
    // Expand only the effort profile. The original ledger and global
    // call, time, token and spend ceilings still apply across every pause.
    pub(crate) fn resume(self, limits: &mut Limits, spare: &mut Duration) {
        limits.chat_timeout = if limits.chat_timeout.is_zero() {
            self.chat_timeout
        } else {
            limits.chat_timeout.min(self.chat_timeout)
        };
        limits.per_request = limits.per_request.min(self.per_request as u64);
        let extra = (*spare).min(Duration::from_secs(30));
        *spare -= extra;
        limits.duration = (limits.duration + extra).min(self.longest());
        let add = self.calls.saturating_sub(limits.calls).min(3);
        limits.calls += add;
        limits.attempts += add;
        limits.local += self.local.saturating_sub(limits.local).min(add);
        limits.reads += self.reads.saturating_sub(limits.reads).min(add);
    }

    /// Open runs one member and one channel may hold at admission, in that
    /// order. PostgreSQL counts them, so every replica must use the same values.
    pub(crate) fn open_runs(self) -> (i64, i64) {
        (self.actor_runs as i64, self.channel_runs as i64)
    }

    pub(crate) fn request_ceilings(self) -> (i32, i32) {
        (self.per_request as i32, self.chat_timeout.as_secs() as i32)
    }

    /// The price cap for one generated image, in micro-USD.
    pub(crate) fn image_price_cap(self) -> u64 {
        self.image_micros as u64
    }

    /// Paid image requests one channel may make in any 24 hours.
    pub(crate) fn images_per_day(self) -> i64 {
        self.images_per_day as i64
    }

    pub(crate) fn longest(&self) -> Duration {
        Duration::from_secs(self.seconds as u64)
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
        let calls = setting("HOOT_MAX_TOOL_CALLS", 50, 1, 50)?;
        let profile = |name: &str, defaults: [usize; 4]| -> Result<[usize; 4]> {
            let Some(raw) = get(name) else {
                return Ok(defaults);
            };
            let fields = raw
                .split(',')
                .map(|v| v.trim().parse::<usize>())
                .collect::<Result<Vec<_>, _>>()
                .with_context(|| format!("Invalid {name}"))?;
            ensure!(
                matches!(&fields[..], [1..=50, 20..=480, 8192..=524288, 1800..=16000]),
                "Invalid {name}"
            );
            Ok(fields.try_into().unwrap())
        };
        let policy = Self {
            profiles: [
                profile("HOOT_EFFORT_QUICK", [10, 60, 196608, 1800])?,
                profile("HOOT_EFFORT_INVESTIGATION", [25, 180, 262144, 1800])?,
                profile("HOOT_EFFORT_DEEP", [50, 480, 524288, 5000])?,
            ],
            per_request: setting("HOOT_REQUEST_MICRO_USD", 720000, 720000, 3600000)?,
            image_micros: setting("HOOT_IMAGE_MICRO_USD", 100_000, 1_000, 1_000_000)?,
            images_per_day: setting("HOOT_IMAGES_PER_CHANNEL_DAY", 20, 1, 1_000)?,
            message_bytes: setting("HOOT_SLACK_MESSAGE_BYTES", 6000, 1, 40000)?,
            calls,
            reads: setting("HOOT_MAX_PROVIDER_READS", calls, 1, calls)?,
            local: setting("HOOT_MAX_LOCAL_CALLS", calls.min(20), 1, calls)?,
            chat_timeout: Duration::from_secs(
                setting("HOOT_PROVIDER_TIMEOUT_SECS", 12, 5, 120)? as u64
            ),
            seconds: setting("HOOT_RUN_DEADLINE_SECS", 480, 20, 480)?,
            bytes: setting("HOOT_MAX_REQUEST_BYTES", 524288, 8192, 524288)?,
            context: setting("HOOT_CONTEXT_TOKENS", 1048576, 4096, 1048576)?,
            tokens: setting("HOOT_RUN_TOKENS", 1_000_000, 8192, 10_000_000)?,
            micros: setting("HOOT_RUN_MICRO_USD", 5_040_000, 1_440_000, 36_720_000)?,
            actor_runs: setting("HOOT_MEMBER_OPEN_RUNS", 8, 1, 1000)?,
            channel_runs: setting("HOOT_CHANNEL_OPEN_RUNS", 24, 1, 1000)?,
        };
        // Apply Budget::reserve's rules to each profile: one planning turn
        // no smaller than synthesis, plus the held-back synthesis itself.
        // Both are bounded by request bytes, not the advertised context.
        for (name, profile) in ["quick", "investigation", "deep dive"].into_iter().zip([
            "HOOT_EFFORT_QUICK",
            "HOOT_EFFORT_INVESTIGATION",
            "HOOT_EFFORT_DEEP",
        ]) {
            let needed = policy.resolve(name).minimum_run_tokens();
            ensure!(
                policy.tokens >= needed,
                "HOOT_RUN_TOKENS must cover exploration and synthesis: {profile} needs {needed}"
            );
        }
        ensure!(
            policy.micros >= policy.per_request * 2,
            "HOOT_RUN_MICRO_USD must cover two requests"
        );
        ensure!(
            policy.channel_runs >= policy.actor_runs,
            "HOOT_CHANNEL_OPEN_RUNS must not be below HOOT_MEMBER_OPEN_RUNS"
        );
        Ok(policy)
    }

    pub(crate) fn resolve(self, profile: &str) -> Limits {
        let [calls, seconds, bytes, final_tokens] = self.profiles[match profile {
            "investigation" => 1,
            "deep dive" => 2,
            _ => 0,
        }];
        let calls = self.calls.min(calls);
        Limits {
            calls,
            reads: self.reads.min(calls),
            local: self.local.min(calls),
            chat_timeout: self.chat_timeout,
            duration: Duration::from_secs(self.seconds.min(seconds) as u64),
            bytes: self.bytes.min(bytes),
            context: self.context,
            tokens: self.tokens,
            micros: self.micros as u64,
            attempts: calls + 1,
            final_tokens: final_tokens as u64,
            per_request: self.per_request as u64,
            model_output: u64::MAX,
            price_nanos: None,
            tool_choice: true,
        }
    }
}

impl Limits {
    pub(crate) fn restrict_attempts(&mut self, cost: Option<i32>, timeout: Option<i32>) {
        if let Some(cost) = cost
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| *n >= 100_000)
        {
            self.per_request = self.per_request.min(cost);
        }
        if let Some(timeout) = timeout
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| *n >= 5)
        {
            self.chat_timeout = self.chat_timeout.min(Duration::from_secs(timeout));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_request_limits_only_lower_attempt_caps_and_survive_resume() {
        let policy = Policy::default();
        let mut limits = policy.resolve("deep dive");
        let spent = 1234;
        limits.micros -= spent;
        let remaining = limits.micros;
        limits.restrict_attempts(Some(200_000), Some(6));
        limits.restrict_attempts(Some(3_000_000), Some(90));
        assert_eq!(limits.per_request, 200_000);
        assert_eq!(limits.chat_timeout, Duration::from_secs(6));
        let mut saved: Limits =
            serde_json::from_value(serde_json::to_value(limits).unwrap()).unwrap();
        let mut spare = Duration::ZERO;
        policy.resume(&mut saved, &mut spare);
        assert_eq!(saved.chat_timeout, Duration::from_secs(6));
        assert_eq!(saved.per_request, 200_000);
        assert_eq!(saved.micros, remaining);

        let mut legacy = serde_json::to_value(limits).unwrap();
        legacy.as_object_mut().unwrap().remove("chat_timeout");
        let mut saved: Limits = serde_json::from_value(legacy).unwrap();
        let mut spare = Duration::ZERO;
        policy.resume(&mut saved, &mut spare);
        assert_eq!(saved.chat_timeout, policy.chat_timeout);
    }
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
    fn resumes_can_spend_only_the_unused_profile_headroom() {
        let policy = Policy::default();
        let mut l = policy.resolve("quick");
        let mut spare = policy.longest() - l.duration;
        let mut total = l.duration;
        let original = l;
        for _ in 0..30 {
            l.duration = Duration::ZERO;
            policy.resume(&mut l, &mut spare);
            total += l.duration;
        }
        assert_eq!(total, policy.longest());
        assert_eq!((l.calls, l.local, l.attempts), (50, 20, 51));
        assert_eq!((l.tokens, l.micros), (original.tokens, original.micros));
    }

    #[test]
    fn startup_uses_the_runtime_planning_and_synthesis_reservation() {
        let env = |pairs: &'static [(&str, &str)]| {
            Policy::load(move |k| pairs.iter().find(|p| p.0 == k).map(|p| p.1.into()))
        };
        // An affordable nondefault profile resolves to the limits reserve() uses.
        let deep = env(&[
            ("HOOT_EFFORT_DEEP", "50,480,524288,8000"),
            ("HOOT_REQUEST_MICRO_USD", "3600000"),
            ("HOOT_RUN_MICRO_USD", "36720000"),
        ])
        .unwrap()
        .resolve("deep dive");
        assert_eq!((deep.final_tokens, deep.per_request), (8000, 3_600_000));
        assert!(deep.minimum_run_tokens() <= deep.tokens);
        // A large context needs no full-window reservation: synthesis and
        // one synthesis-sized turn fit far below two 1M windows.
        let lean = env(&[("HOOT_RUN_TOKENS", "70000")]).unwrap();
        assert_eq!(lean.context, 1_048_576);
        assert!(lean.resolve("deep dive").minimum_run_tokens() <= 70_000);
        let error = env(&[("HOOT_RUN_TOKENS", "30000")]).err().unwrap();
        assert!(
            error
                .to_string()
                .contains("must cover exploration and synthesis: HOOT_EFFORT_QUICK needs")
        );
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
    fn intent_and_startup_validation() {
        let raised = Policy::load(|k| match k {
            "HOOT_PROVIDER_TIMEOUT_SECS" => Some("45".into()),
            "HOOT_EFFORT_QUICK" => Some("25,180,262144,8000".into()),
            "HOOT_REQUEST_MICRO_USD" => Some("1500000".into()),
            _ => None,
        })
        .unwrap()
        .resolve("quick");
        assert_eq!(
            (raised.calls, raised.final_tokens, raised.per_request),
            (25, 8000, 1500000)
        );
        assert_eq!(raised.chat_timeout, Duration::from_secs(45));
        for (text, calls, seconds) in [
            ("hello", 10, 60),
            ("investigation", 25, 180),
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
            ("HOOT_EFFORT_DEEP", "1,2"),
            ("HOOT_EFFORT_QUICK", "51,30,65536,2000"),
            ("HOOT_SLACK_MESSAGE_BYTES", "40001"),
            ("HOOT_RUN_DEADLINE_SECS", "0"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", "4"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", "121"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", "45s"),
            ("HOOT_PROVIDER_TIMEOUT_SECS", ""),
            ("HOOT_RUN_TOKENS", "8192"),
            ("HOOT_MAX_REQUEST_BYTES", "bad"),
            ("HOOT_RUN_MICRO_USD", "1"),
            ("HOOT_MEMBER_OPEN_RUNS", "0"),
            ("HOOT_MEMBER_OPEN_RUNS", "25"),
            ("HOOT_CHANNEL_OPEN_RUNS", "7"),
            ("HOOT_CHANNEL_OPEN_RUNS", "1001"),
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
