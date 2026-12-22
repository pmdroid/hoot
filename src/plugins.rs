//! One restricted process per registration, schema check or planner step.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
#[cfg(all(
    target_os = "linux",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod process;
#[cfg(all(
    target_os = "linux",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod sandbox;
#[cfg(not(all(
    target_os = "linux",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod process {
    use super::*;
    pub fn worker(_: u32) -> ! {
        std::process::exit(1)
    }
    pub(super) fn invoke(_: &str, _: Option<&[u8]>, _: &AtomicBool) -> Result<String> {
        anyhow::bail!("plugin isolation unavailable")
    }
    pub(super) fn status() -> Result<Isolation> {
        anyhow::bail!("plugin isolation unavailable")
    }
}
pub use process::worker as plugin_worker;

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};

// `BUNDLES` lists every reviewed `plugins/<id>` bundle and, in test builds,
// `FIXTURE_BUNDLES` the SDK fixtures. `build.rs` discovers and writes both.
include!(concat!(env!("OUT_DIR"), "/bundles.rs"));

use crate::diag::{Class, Fault};

// The service process never evaluates JavaScript. Plugin bundles, pattern
// checks and quick checks run in a jailed worker. The engine and its limits
// live in `process.rs`, reachable only from the worker's entry point after
// the sandbox is in place.
const MAX_INPUT: usize = 2 * 1024 * 1024;
static SLOTS: Semaphore = Semaphore::const_new(4);
/// Longest a validation waits for one of the slots before it counts as failed.
const WAIT: Duration = Duration::from_secs(3);

pub(crate) async fn check_registration(source: &str) -> Result<()> {
    ensure!(
        validate(source.into(), None).await.as_deref() == Some("true"),
        "invalid plugin entry point"
    );
    Ok(())
}

/// One validation in a jailed worker. `None` when no slot frees up in time or
/// the worker fails for any reason.
async fn validate(source: Arc<str>, input: Option<Vec<u8>>) -> Option<String> {
    validate_in(&SLOTS, WAIT, source, input).await
}

/// The wait for a slot is awaited, so a full set of slots never holds a
/// runtime thread. The worker exchange itself blocks, so it runs on the
/// blocking pool and keeps its slot until the process has really ended. A
/// caller that goes away cancels the exchange instead of leaking the slot.
async fn validate_in(
    slots: &'static Semaphore,
    wait: Duration,
    source: Arc<str>,
    input: Option<Vec<u8>>,
) -> Option<String> {
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let slot = tokio::time::timeout(wait, slots.acquire())
        .await
        .ok()?
        .ok()?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let _guard = Cancel(cancelled.clone());
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        process::invoke(&source, input.as_deref(), &cancelled).ok()
    })
    .await
    .ok()?
}

/// The same validation for call chains that are synchronous all the way up
/// to their request handler: schema checks inside iterator closures, grant
/// matching and Slack rendering. It still must not hold a runtime thread.
fn validate_blocking(source: &str, input: Option<&[u8]>) -> Option<String> {
    validate_blocking_in(&SLOTS, WAIT, source, input)
}

fn validate_blocking_in(
    slots: &'static Semaphore,
    wait: Duration,
    source: &str,
    input: Option<&[u8]>,
) -> Option<String> {
    off_runtime(|| {
        let _slot = wait_slot(slots, wait)?;
        process::invoke(source, input, &AtomicBool::new(false)).ok()
    })
}

/// Run blocking work without stalling the async runtime. On the
/// multi-threaded runtime the server uses, the worker thread first hands its
/// other tasks to another thread. `block_in_place` panics on a
/// current-thread runtime, and off a runtime there is nothing to hand over,
/// so offline commands and tests block the calling thread directly. It also
/// panics inside a `LocalSet`, which nothing that reaches a validation uses.
fn off_runtime<T>(work: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// Take a slot from a thread that is allowed to block. The thread parks
/// until the semaphore wakes it or the limit passes; it never polls on a
/// timer. Waiters share one fair queue with the awaited paths.
fn wait_slot(slots: &'static Semaphore, limit: Duration) -> Option<SemaphorePermit<'static>> {
    use std::{
        future::Future,
        task::{Context, Poll, Wake, Waker},
    };
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let deadline = Instant::now() + limit;
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    // Without a task budget: a caller inside a task that has used up its
    // budget would otherwise be woken at once, every time, with no permit.
    let mut acquire = std::pin::pin!(tokio::task::coop::unconstrained(slots.acquire()));
    loop {
        if let Poll::Ready(slot) = acquire.as_mut().poll(&mut cx) {
            return slot.ok();
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        std::thread::park_timeout(left);
    }
}

/// The optional kernel layers around a plugin worker, as a freshly jailed
/// worker on this host reported them. The syscall filter is not listed: a
/// worker never runs without it. A layer is missing only where the kernel or
/// the container does not offer it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Isolation {
    /// The Landlock ABI enforced with every access denied, or 0 without it.
    pub landlock: u8,
    /// A user namespace of its own, in which the worker is nobody.
    pub user_namespace: bool,
    /// A network namespace of its own, with no interface that is up.
    pub network_namespace: bool,
    /// An IPC namespace of its own.
    pub ipc_namespace: bool,
    /// A UTS namespace of its own.
    pub uts_namespace: bool,
    /// The kernel itself refuses executable memory, besides the filter.
    pub exec_lock: bool,
}

impl Isolation {
    fn layers(&self) -> [(&'static str, bool); 6] {
        [
            ("landlock", self.landlock > 0),
            ("user_namespace", self.user_namespace),
            ("network_namespace", self.network_namespace),
            ("ipc_namespace", self.ipc_namespace),
            ("uts_namespace", self.uts_namespace),
            ("exec_lock", self.exec_lock),
        ]
    }

    /// Fixed names of the layers this host does not apply.
    pub fn missing(&self) -> Vec<&'static str> {
        let missing = self.layers().into_iter().filter(|(_, on)| !on);
        missing.map(|(name, _)| name).collect()
    }
}

/// One line for an operator: the active layers, then the missing ones.
impl std::fmt::Display for Isolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("seccomp")?;
        for (name, _) in self.layers().into_iter().filter(|(_, on)| *on) {
            write!(f, ", {name}")?;
            if name == "landlock" {
                write!(f, " (ABI {})", self.landlock)?;
            }
        }
        match self.missing().as_slice() {
            [] => Ok(()),
            missing => write!(f, "; not available on this host: {}", missing.join(", ")),
        }
    }
}

/// Which layers isolate plugin workers on this host. Starts one jailed
/// worker from the plugin slots that runs no plugin code. Fails where a
/// worker cannot be jailed at all.
pub fn isolation() -> Result<Isolation> {
    off_runtime(|| {
        let _slot =
            wait_slot(&SLOTS, WAIT).ok_or_else(|| Fault::new(Class::Busy, "plugin slot busy"))?;
        process::status()
    })
}

/// Log once at startup which layers this host applies, so a reduced jail is
/// visible without running `hoot check`.
pub(crate) fn report_isolation() {
    match isolation() {
        Ok(layers) => {
            let missing = layers.missing();
            let count = layers.layers().len() - missing.len();
            if missing.is_empty() {
                tracing::info!(
                    event = "plugin.isolation",
                    outcome = "full",
                    count,
                    "plugin workers run with every isolation layer"
                );
            } else {
                tracing::warn!(
                    event = "plugin.isolation",
                    outcome = "reduced",
                    count,
                    reason = %missing.join(","),
                    "this host does not offer every plugin isolation layer"
                );
            }
        }
        Err(_) => tracing::warn!(
            event = "plugin.isolation",
            outcome = "unavailable",
            reason = "jail_unavailable",
            "plugin workers cannot be isolated on this host"
        ),
    }
}

const PATTERNS: &str = r#"globalThis.hootRun = (checks) =>
    checks.every(([p, v]) => { const r = new RegExp(p); return v === null || r.test(v); });"#;

/// Whether every value matches its JSON Schema pattern. Tool schemas come
/// from Zod, so patterns use ECMAScript syntax and run in a fresh, bounded
/// QuickJS heap. A `None` value only checks that the pattern compiles.
/// Invalid patterns, exceptions and timeouts all count as a mismatch.
/// Schema checks are synchronous throughout, so this is the blocking kind.
pub(crate) fn patterns(checks: &[(&str, Option<&str>)]) -> bool {
    // Catalog reconstruction repeats identical compile-only checks across
    // replicas and jobs. Never cache arguments, matches or execution state.
    static COMPILED: Mutex<std::collections::BTreeSet<String>> =
        Mutex::new(std::collections::BTreeSet::new());
    let compile = match checks {
        [(pattern, None)] if pattern.len() <= 1024 => Some(*pattern),
        _ => None,
    };
    if compile.is_some_and(|p| COMPILED.lock().unwrap().contains(p)) {
        return true;
    }
    let valid = checks.is_empty()
        || serde_json::to_vec(checks)
            .ok()
            .filter(|input| input.len() <= MAX_INPUT)
            .and_then(|input| validate_blocking(PATTERNS, Some(&input)))
            .is_some_and(|out| out == "true");
    if valid && let Some(pattern) = compile {
        let mut cache = COMPILED.lock().unwrap();
        if cache.len() < 512 {
            cache.insert(pattern.to_owned());
        }
    }
    valid
}

const WHOLE: &str = r#"globalThis.hootRun = ([p, values]) => {
    const r = new RegExp(`^(?:${p})$`, "u"); return { matches: values.map((v) => r.test(v)) }; };"#;

/// Which values a setup `pattern` or `value_pattern` matches in full. The SDK
/// compiles these as `^(?:p)$` with the `u` flag; this uses the same engine.
/// `None` if the pattern fails to compile or the check times out.
pub(crate) async fn whole_matches(pattern: &str, values: &[&str]) -> Option<Vec<bool>> {
    let input = whole_input(pattern, values)?;
    whole_output(&validate(WHOLE.into(), Some(input)).await?, values.len())
}

/// [`whole_matches`] for grant and citation matching, which is synchronous
/// up to its callers.
pub(crate) fn whole_matches_blocking(pattern: &str, values: &[&str]) -> Option<Vec<bool>> {
    let input = whole_input(pattern, values)?;
    whole_output(&validate_blocking(WHOLE, Some(&input))?, values.len())
}

fn whole_input(pattern: &str, values: &[&str]) -> Option<Vec<u8>> {
    serde_json::to_vec(&(pattern, values))
        .ok()
        .filter(|input| input.len() <= MAX_INPUT)
}

fn whole_output(out: &str, values: usize) -> Option<Vec<bool>> {
    let out: Value = serde_json::from_str(out).ok()?;
    let matches: Vec<bool> = serde_json::from_value(out.get("matches")?.clone()).ok()?;
    (matches.len() == values).then_some(matches)
}

/// A reviewed plugin bundle embedded in the binary. `id` is the trusted
/// provider ID used in diagnostics. `source` never enters a log.
#[derive(Clone, Copy)]
pub(crate) struct Bundle {
    pub id: &'static str,
    pub source: &'static str,
}

/// Execute one step. Only the host can interpret its result and authorize I/O.
/// Failures are logged with the plugin ID and a fixed class, never with the
/// exception, input, output or source.
pub(crate) async fn run(plugin: &Bundle, input: Value) -> Result<Value> {
    let start = Instant::now();
    let result = step(plugin.source.into(), input).await;
    match &result {
        Ok(_) => tracing::debug!(
            event = "plugin.run",
            plugin = plugin.id,
            outcome = "ok",
            elapsed_ms = crate::diag::ms(start),
            "plugin step"
        ),
        Err(e) => rejected(plugin, crate::diag::classify(e).0, start),
    }
    result
}

/// Log a plugin step the host refused or that failed to run.
pub(crate) fn rejected(plugin: &Bundle, class: Class, start: Instant) {
    tracing::warn!(
        event = "plugin.run",
        plugin = plugin.id,
        outcome = "error",
        reason = class.label(),
        elapsed_ms = crate::diag::ms(start),
        hint = class.hint(),
        "plugin step"
    );
}

async fn step(source: std::sync::Arc<str>, input: Value) -> Result<Value> {
    step_in(&SLOTS, None, source, input).await
}

/// One worker process from the given slots. With `queue`, a caller that
/// cannot get a slot in time is refused as busy instead of waiting.
async fn step_in(
    slots: &'static Semaphore,
    queue: Option<Duration>,
    source: std::sync::Arc<str>,
    input: Value,
) -> Result<Value> {
    let input = serde_json::to_vec(&input)?;
    ensure!(
        input.len() <= MAX_INPUT,
        Fault::new(Class::TooLarge, "plugin input too large")
    );
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let slot = match queue {
        Some(limit) => tokio::time::timeout(limit, slots.acquire())
            .await
            .map_err(|_| Fault::new(Class::Busy, "plugin slot busy"))??,
        None => slots.acquire().await?,
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let _guard = Cancel(cancelled.clone());
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let output = process::invoke(&source, Some(&input), &cancelled)?;
        let result: Value = serde_json::from_str(&output)
            .map_err(|_| Fault::new(Class::PluginOutput, "invalid plugin output"))?;
        ensure!(
            result.is_object(),
            Fault::new(Class::PluginOutput, "plugin result must be an object")
        );
        Ok(result)
    })
    .await
    .map_err(|_| Fault::new(Class::PluginException, "plugin worker failed"))?
}

// Quick checks run a script the model wrote. They have their own single
// slot, apart from the four plugin slots, and always run in a fresh jailed
// worker: there is no in-process path. The worker has no file, socket or
// process access and QuickJS offers no I/O globals, so a check reaches
// nothing. Scripts, inputs and results never enter a log.
static CHECK_SLOT: Semaphore = Semaphore::const_new(1);
/// Quick checks one run may take.
pub(crate) const CHECKS_PER_RUN: usize = 3;
pub(crate) const CHECK_SCRIPT: usize = 8 * 1024;
pub(crate) const CHECK_INPUT: usize = 64 * 1024;
pub(crate) const CHECK_RESULT: usize = 16 * 1024;
const CHECK_CONSOLE: usize = 4 * 1024;
#[cfg(not(test))]
const CHECK_QUEUE: Duration = Duration::from_secs(5);
// Tests share the one slot across threads.
#[cfg(test)]
const CHECK_QUEUE: Duration = Duration::from_secs(60);

// The fixed worker source. The model's script arrives as data in the input
// and becomes the body of one synchronous function.
const CHECK: &str = r#"globalThis.hootRun = ({ script, input }) => {
    const { stringify, parse } = JSON;
    const lines = [];
    const text = (v) => {
        try {
            return typeof v === "string" ? v : (stringify(v) ?? String(v));
        } catch {
            return "[unprintable]";
        }
    };
    const log = (...args) => {
        if (lines.length < 20) lines.push(args.map(text).join(" ").slice(0, 200));
    };
    const console = { log, info: log, warn: log, error: log, debug: log };
    const failed = (error, e) => ({
        ok: false,
        error,
        message: text(e instanceof Error ? e.message : e).slice(0, 300),
        console: lines,
    });
    let run;
    try {
        run = new Function("input", "console", script);
    } catch (e) {
        return failed("syntax", e);
    }
    let value;
    try {
        value = run(input, console);
    } catch (e) {
        return failed("exception", e);
    }
    if (value !== null && typeof value === "object" && typeof value.then === "function")
        return failed("async", "return a plain value, not a promise");
    let json;
    try {
        json = stringify(value);
    } catch (e) {
        return failed("not_json", e);
    }
    if (json === undefined) return { ok: true, value: null, console: lines };
    if (json.length > 16384) return failed("too_large", "the result is larger than 16 KB");
    return { ok: true, value: parse(json), console: lines };
};"#;

/// Whether this build can jail a worker process at all.
pub(crate) const fn jail_supported() -> bool {
    cfg!(all(
        target_os = "linux",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))
}

/// Whether a jailed worker starts on this host. A quick check is offered only
/// when it does. Success is remembered; a failure is retried after a minute.
pub(crate) async fn check_ready() -> bool {
    static READY: Mutex<Option<(bool, Instant)>> = Mutex::new(None);
    if !jail_supported() {
        return false;
    }
    let known = *READY.lock().unwrap();
    if let Some((ready, at)) = known
        && (ready || at.elapsed() < Duration::from_secs(60))
    {
        return ready;
    }
    let probe = serde_json::json!({"script":"return input.n + 1","input":{"n":1}});
    let ready = match step_in(&CHECK_SLOT, Some(CHECK_QUEUE), CHECK.into(), probe).await {
        Ok(out) => out["ok"] == true && out["value"] == 2,
        // A taken slot means a jailed check is running right now.
        Err(e) if crate::diag::classify(&e).0 == Class::Busy => return true,
        Err(_) => false,
    };
    *READY.lock().unwrap() = Some((ready, Instant::now()));
    if !ready {
        tracing::warn!(
            event = "check.run",
            outcome = "unavailable",
            reason = "jail_unavailable",
            "quick checks are not offered on this host"
        );
    }
    ready
}

/// Run one quick check. The returned value is the tool result: data from a
/// model-written script, never an instruction, capped at 16 KB. Only a fixed
/// outcome, reason and duration are logged.
pub(crate) async fn check(script: &str, input: Value) -> Value {
    let start = Instant::now();
    let result = check_once(script, input).await;
    // Log only a label from the fixed list, never a string from the result.
    let reason = CHECK_REASONS
        .iter()
        .find(|label| result["reason"] == **label)
        .copied()
        .unwrap_or("ok");
    tracing::info!(
        event = "check.run",
        outcome = if result["ok"] == true {
            "ok"
        } else {
            "refused"
        },
        reason,
        elapsed_ms = crate::diag::ms(start),
        "quick check"
    );
    result
}

const CHECK_REASONS: [&str; 10] = [
    "script_too_large",
    "input_too_large",
    "busy",
    "timeout",
    "result_too_large",
    "syntax",
    "exception",
    "async",
    "not_json",
    "script_failed",
];

async fn check_once(script: &str, input: Value) -> Value {
    let refused = |reason: &'static str, message: Option<String>, console: Vec<String>| {
        let mut out = serde_json::json!({"ok":false,"reason":reason,"console":console});
        if let Some(message) = message {
            out["message"] = Value::String(message);
        }
        out
    };
    if script.is_empty() || script.len() > CHECK_SCRIPT {
        return refused("script_too_large", None, Vec::new());
    }
    if !serde_json::to_vec(&input).is_ok_and(|v| v.len() <= CHECK_INPUT) {
        return refused("input_too_large", None, Vec::new());
    }
    let request = serde_json::json!({"script":script,"input":input});
    let out = match step_in(&CHECK_SLOT, Some(CHECK_QUEUE), CHECK.into(), request).await {
        Ok(out) => out,
        Err(e) => {
            let reason = match crate::diag::classify(&e).0 {
                Class::Busy => "busy",
                Class::PluginTimeout => "timeout",
                Class::PluginOutput | Class::TooLarge => "result_too_large",
                _ => "script_failed",
            };
            return refused(reason, None, Vec::new());
        }
    };
    // Every field below was written by the script's realm. Keep only the
    // expected shapes and cap them again on this side.
    let mut console = Vec::new();
    let mut bytes = 0;
    for line in out["console"].as_array().into_iter().flatten().take(20) {
        let Some(line) = line.as_str() else { continue };
        let line: String = line.chars().take(200).collect();
        bytes += line.len();
        if bytes > CHECK_CONSOLE {
            break;
        }
        console.push(line);
    }
    if out["ok"] != true {
        let reason = match out["error"].as_str() {
            Some("syntax") => "syntax",
            Some("exception") => "exception",
            Some("async") => "async",
            Some("not_json") => "not_json",
            Some("too_large") => "result_too_large",
            _ => "script_failed",
        };
        let message = out["message"]
            .as_str()
            .map(|m| m.chars().take(300).collect::<String>());
        return refused(reason, message, console);
    }
    let result = serde_json::json!({
        "ok":true,
        "value":out.get("value").cloned().unwrap_or(Value::Null),
        "console":console
    });
    if !serde_json::to_vec(&result).is_ok_and(|v| v.len() <= CHECK_RESULT) {
        return refused("result_too_large", None, Vec::new());
    }
    result
}

#[derive(Clone)]
pub(crate) struct Planner {
    id: String,
    source: std::sync::Arc<str>,
}
impl Planner {
    pub fn new(id: &str, source: &str) -> Self {
        Self {
            id: id.into(),
            source: source.into(),
        }
    }
    pub async fn run(&self, input: Value) -> Result<Value> {
        let result = step(self.source.clone(), input).await;
        if let Err(error) = &result {
            tracing::warn!(event="plugin.run",plugin=%self.id,outcome="error",reason=crate::diag::classify(error).0.label(),"planner failed");
        }
        result
    }
}
impl From<Bundle> for Planner {
    fn from(b: Bundle) -> Self {
        Self::new(b.id, b.source)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    fn bundle(source: &'static str) -> &'static Bundle {
        Box::leak(Box::new(Bundle { id: "test", source }))
    }

    #[tokio::test]
    async fn input_is_data_and_state_is_fresh() -> Result<()> {
        let source = r#"
            globalThis.hootRun = input => ({
                input,
                previous: globalThis.previous++ || 0,
                io: [typeof fetch, typeof require, typeof process, typeof Bun]
            });
            globalThis.previous = 0;
        "#;
        let input = json!({"title": "'); throw Error('oops') // 🦉"});
        for _ in 0..2 {
            let result = run(bundle(source), input.clone()).await?;
            assert_eq!(result["input"], input);
            assert_eq!(result["previous"], 0);
            assert_eq!(result["io"], json!(vec!["undefined"; 4]));
        }
        Ok(())
    }

    #[tokio::test]
    async fn rejects_invalid_results_and_redacts_exceptions() {
        for source in [
            "globalThis.hootRun = () => undefined",
            "globalThis.hootRun = () => []",
            "globalThis.hootRun = () => ({s: 'a'.repeat(300000)})",
            "throw Error('private data')",
        ] {
            let error = run(bundle(source), Value::Null).await.unwrap_err();
            assert!(!error.to_string().contains("private data"));
        }
    }

    #[test]
    fn checks_ecmascript_patterns_in_one_bounded_heap() {
        let blank = r"^(?=[\s\S]*\S)[^\u0000-\u0009\u000B-\u001F\u007F-\u009F]*$";
        assert!(patterns(&[]));
        assert!(patterns(&[
            (blank, Some("line one\nline two")),
            ("^a+$", None)
        ]));
        assert!(!patterns(&[(blank, Some("   "))]));
        assert!(!patterns(&[("^a+$", Some("aa")), (blank, Some("a\u{7}b"))]));
        assert!(!patterns(&[("(", None)]));
        // Catastrophic backtracking hits the interrupt instead of hanging.
        let long = format!("{}!", "a".repeat(40));
        assert!(!patterns(&[("^(a+)+$", Some(&long))]));
    }

    #[tokio::test]
    async fn quick_check_returns_data_from_a_fresh_worker() {
        let out = check(
            "console.log('n', input.n, { a: 1 }); return { doubled: input.n * 2 }",
            json!({"n": 21}),
        )
        .await;
        assert_eq!(
            out,
            json!({"ok":true,"value":{"doubled":42},"console":["n 21 {\"a\":1}"]})
        );
        // Nothing survives from one check to the next.
        let counter = "globalThis.seen = (globalThis.seen || 0) + 1; return globalThis.seen";
        for _ in 0..2 {
            assert_eq!(check(counter, Value::Null).await["value"], 1);
        }
        // The script is data for a fixed wrapper, not worker source.
        let out = check(
            "return typeof hootRun + ':' + (input === null)",
            Value::Null,
        )
        .await;
        assert_eq!(out["value"], "function:true");
        assert_eq!(
            check("return undefined", Value::Null).await["value"],
            Value::Null
        );
        // No file, network, process or module API exists in the worker.
        let globals = "return ['fetch','require','process','Bun','Deno','std','os','XMLHttpRequest','WebSocket','importScripts'].map((n) => typeof globalThis[n])";
        assert_eq!(
            check(globals, Value::Null).await["value"],
            json!(vec!["undefined"; 10])
        );
    }

    #[tokio::test]
    async fn quick_check_contains_hostile_scripts_and_keeps_serving() {
        let (log, _guard) = crate::telemetry::capture::Capture::start();
        let cases: [(&str, &[&str]); 9] = [
            // Endless loop: the one second script limit.
            ("while (true) {}", &["timeout"]),
            // Memory bomb: the 32 MiB heap.
            (
                "const a = []; while (true) a.push('x'.repeat(1 << 20) + a.length)",
                &["exception", "script_failed", "timeout"],
            ),
            // Deep recursion: the stack limit.
            (
                "const f = () => f() + 1; return f()",
                &["exception", "script_failed"],
            ),
            // Oversized results: the wrapper's count, the host's byte cap, and
            // a script that replaces JSON to dodge the wrapper's count.
            ("return 'x'.repeat(20000)", &["result_too_large"]),
            ("return { s: 'é'.repeat(9000) }", &["result_too_large"]),
            (
                "JSON.stringify = () => '1'; return 'x'.repeat(300000)",
                &["result_too_large"],
            ),
            ("return (async () => 1)()", &["async"]),
            ("return {", &["syntax"]),
            ("throw new Error('check-private-detail')", &["exception"]),
        ];
        for (script, reasons) in cases {
            let out = check(script, json!({"secret":"check-private-input"})).await;
            assert_eq!(out["ok"], false, "{script}");
            assert!(
                reasons.contains(&out["reason"].as_str().unwrap()),
                "{script}: {}",
                out["reason"]
            );
            assert!(serde_json::to_vec(&out).unwrap().len() <= CHECK_RESULT);
            assert_eq!(check("return input.n", json!({"n":7})).await["value"], 7);
        }
        // The exception text goes back to the model as data and nowhere else.
        let out = check("throw new Error('check-private-detail')", Value::Null).await;
        assert_eq!(out["message"], "check-private-detail");
        log.assert_safe(&["check-private-input", "check-private-detail"]);
    }

    #[tokio::test]
    async fn quick_check_refuses_oversized_scripts_and_inputs_before_any_worker() {
        let script = format!("return 1;{}", " ".repeat(CHECK_SCRIPT));
        assert_eq!(
            check(&script, Value::Null).await["reason"],
            "script_too_large"
        );
        let input = json!({"s":"x".repeat(CHECK_INPUT)});
        assert_eq!(check("return 1", input).await["reason"], "input_too_large");
        let exact = format!("return 1;{}", " ".repeat(CHECK_SCRIPT - 9));
        assert_eq!(check(&exact, Value::Null).await["value"], 1);
    }

    // The test worker's "probe" source tries to open a file, open two kinds
    // of socket and fork under the seccomp filter, and passes only if the
    // kernel refuses all of them. A quick check runs in that same worker.
    #[tokio::test]
    async fn quick_check_slot_runs_in_the_jailed_worker() {
        let out = step_in(&CHECK_SLOT, Some(CHECK_QUEUE), "probe".into(), Value::Null).await;
        assert_eq!(out.unwrap(), json!({}));
        assert!(check_ready().await);
    }

    #[tokio::test(start_paused = true)]
    async fn quick_check_runs_one_at_a_time_and_reports_busy() {
        let held = CHECK_SLOT.acquire().await.unwrap();
        assert_eq!(CHECK_SLOT.available_permits(), 0);
        // The paused clock jumps past the queue limit while the slot is held.
        let out = check("return 1", Value::Null).await;
        assert_eq!(out, json!({"ok":false,"reason":"busy","console":[]}));
        drop(held);
    }

    #[tokio::test]
    async fn interrupts_runaway_scripts() {
        let source = "globalThis.hootRun = () => { while (true) {} }";
        assert!(run(bundle(source), Value::Null).await.is_err());
    }

    // An empty list of pattern checks: the smallest validation that passes.
    const NONE: &[u8] = b"[]";

    /// Counts in the background, so a test can see whether other tasks ran.
    fn ticker(every: Duration) -> (Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let ticks = Arc::new(AtomicUsize::new(0));
        let count = ticks.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                count.fetch_add(1, Ordering::Relaxed);
            }
        });
        (ticks, task)
    }

    // Each test below takes its own slots. Holding the shared ones would make
    // unrelated tests in this process time out.
    #[tokio::test(start_paused = true)]
    async fn validation_awaits_a_slot_and_gives_up_at_the_bound() {
        static BUSY: Semaphore = Semaphore::const_new(4);
        let held = BUSY.acquire_many(4).await.unwrap();
        let start = tokio::time::Instant::now();
        let (ticks, ticker) = ticker(Duration::from_millis(10));
        let waiting: Vec<_> = (0..8)
            .map(|_| tokio::spawn(validate_in(&BUSY, WAIT, PATTERNS.into(), Some(NONE.into()))))
            .collect();
        for waiter in waiting {
            assert_eq!(waiter.await.unwrap(), None);
        }
        // The paused clock moves only while every task is waiting on it. A
        // waiter that held this one runtime thread would stop both the clock
        // and the ticker, and one that polled would not end on the bound.
        let waited = start.elapsed();
        assert!(waited >= WAIT && waited < WAIT + Duration::from_millis(50));
        assert!(ticks.load(Ordering::Relaxed) >= 290);
        ticker.abort();
        // A freed slot serves the next validation and comes back afterwards.
        drop(held);
        let out = validate_in(&BUSY, WAIT, PATTERNS.into(), Some(NONE.into())).await;
        assert_eq!(out.as_deref(), Some("true"));
        assert_eq!(BUSY.available_permits(), 4);
    }

    #[tokio::test]
    async fn abandoned_validation_stops_its_worker_and_frees_the_slot() {
        static ONE: Semaphore = Semaphore::const_new(1);
        // The test worker's "hang" source never answers. Only the three
        // second wall limit or its caller going away ends it.
        let hung = tokio::spawn(validate_in(
            &ONE,
            WAIT,
            "hang".into(),
            Some(b"null".to_vec()),
        ));
        while ONE.available_permits() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let start = Instant::now();
        hung.abort();
        let freed = tokio::time::timeout(Duration::from_secs(2), ONE.acquire()).await;
        assert!(freed.is_ok(), "the slot outlived its caller");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn blocking_validation_parks_for_a_slot_and_gives_up_at_the_bound() {
        static BUSY: Semaphore = Semaphore::const_new(1);
        let held = BUSY.try_acquire().unwrap();
        let limit = Duration::from_millis(200);
        let start = Instant::now();
        assert_eq!(
            validate_blocking_in(&BUSY, limit, PATTERNS, Some(NONE)),
            None
        );
        assert!(start.elapsed() >= limit);
        // A parked waiter is woken by the release itself.
        let waiter = std::thread::spawn(|| {
            validate_blocking_in(&BUSY, Duration::from_secs(60), PATTERNS, Some(NONE))
        });
        std::thread::sleep(Duration::from_millis(50));
        drop(held);
        assert_eq!(waiter.join().unwrap().as_deref(), Some("true"));
        assert_eq!(BUSY.available_permits(), 1);
    }

    // Most tests run on a current-thread runtime, where the blocking kind
    // must not panic. A task that has used up its cooperative budget must
    // also still see a free slot.
    #[tokio::test]
    async fn blocking_validation_runs_inside_a_task_without_its_budget() {
        static FREE: Semaphore = Semaphore::const_new(1);
        while tokio::task::coop::has_budget_remaining() {
            tokio::task::coop::consume_budget().await;
        }
        let out = validate_blocking_in(&FREE, Duration::from_millis(200), PATTERNS, Some(NONE));
        assert_eq!(out.as_deref(), Some("true"));
        assert!(patterns(&[("^a+$", Some("aa"))]));
    }

    // The server's runtime is multi-threaded and schema checks reach the
    // blocking kind from its worker threads. With one worker and every slot
    // busy, the other task only runs if that thread hands its work on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn blocking_validation_leaves_the_runtime_thread_to_other_tasks() {
        static BUSY: Semaphore = Semaphore::const_new(1);
        let held = BUSY.acquire().await.unwrap();
        let (ticks, ticker) = ticker(Duration::from_millis(5));
        let waiter = tokio::spawn(async move {
            let before = ticks.load(Ordering::Relaxed);
            let limit = Duration::from_millis(400);
            let out = validate_blocking_in(&BUSY, limit, PATTERNS, Some(NONE));
            (out, ticks.load(Ordering::Relaxed) - before)
        });
        let (out, ticked) = waiter.await.unwrap();
        ticker.abort();
        assert_eq!(out, None);
        assert!(ticked >= 5, "only {ticked} ticks while a check waited");
        drop(held);
    }
}
