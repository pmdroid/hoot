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
use rquickjs::{Context, Function, Runtime};
use serde_json::Value;
use tokio::sync::Semaphore;

// `BUNDLES` lists every reviewed `plugins/<id>` bundle and, in test builds,
// `FIXTURE_BUNDLES` the SDK fixtures. `build.rs` discovers and writes both.
include!(concat!(env!("OUT_DIR"), "/bundles.rs"));

use crate::diag::{Class, Fault};

const HEAP: usize = 32 * 1024 * 1024;
const MAX_INPUT: usize = 2 * 1024 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;
const LIMIT: Duration = Duration::from_secs(1);
static SLOTS: Semaphore = Semaphore::const_new(4);

// No JavaScript exception, input or source text may enter host diagnostics.
fn execute(source: &str, input: Vec<u8>) -> rquickjs::Result<Option<String>> {
    with_planner(source, |ctx, run| {
        let result: rquickjs::Value = run.call((ctx.json_parse(input)?,))?;
        let json = ctx.json_stringify(result)?;
        json.map(|s| s.to_string()).transpose()
    })
}

pub(crate) fn citation(url: &str, grants: &[crate::Grant]) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.as_str() != url || url.contains(['|', '<', '>']) {
        return None;
    }
    for &(id, source) in BUNDLES {
        let Some(scope) = crate::broker::scoped::scope(id) else {
            continue;
        };
        if !parsed.host_str()?.ends_with(&format!(".{}", scope.domain)) {
            continue;
        }
        let grant = grants
            .iter()
            .find(|g| g.plugin == id && scope.supports(g))?;
        let resource = &grant.resource;
        let input=serde_json::to_vec(&serde_json::json!({"operation":"citation","resource":resource,"args":{"url":url},"results":[]})).ok()?;
        let output: Value = serde_json::from_str(&execute(source, input).ok()??).ok()?;
        let label = output["done"]["data"]["label"].as_str()?;
        if label.len() <= 100
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" #._-".contains(&c))
        {
            return Some(label.into());
        }
    }
    None
}

pub(crate) fn check_registration(source: &str) -> Result<()> {
    ensure!(
        validate(source, None).as_deref() == Some("true"),
        "invalid plugin entry point"
    );
    Ok(())
}

fn validate(source: &str, input: Option<&[u8]>) -> Option<String> {
    let start = Instant::now();
    loop {
        if let Ok(_permit) = SLOTS.try_acquire() {
            return process::invoke(source, input, &AtomicBool::new(false)).ok();
        }
        if start.elapsed() >= Duration::from_secs(3) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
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
    let start = Instant::now();
    loop {
        if let Ok(_permit) = SLOTS.try_acquire() {
            return process::status();
        }
        ensure!(
            start.elapsed() < Duration::from_secs(3),
            Fault::new(Class::Busy, "plugin slot busy")
        );
        std::thread::sleep(Duration::from_millis(1));
    }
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

fn with_planner<T>(
    source: &str,
    f: impl for<'js> FnOnce(rquickjs::Ctx<'js>, Function<'js>) -> rquickjs::Result<T>,
) -> rquickjs::Result<T> {
    let deadline = Instant::now() + LIMIT;
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(HEAP);
    runtime.set_max_stack_size(512 * 1024);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        ctx.eval::<(), _>(source)?;
        let run: Function = ctx.globals().get("hootRun")?;
        f(ctx, run)
    })
}

const PATTERNS: &str = r#"globalThis.hootRun = (checks) =>
    checks.every(([p, v]) => { const r = new RegExp(p); return v === null || r.test(v); });"#;

/// Whether every value matches its JSON Schema pattern. Tool schemas come
/// from Zod, so patterns use ECMAScript syntax and run in a fresh, bounded
/// QuickJS heap. A `None` value only checks that the pattern compiles.
/// Invalid patterns, exceptions and timeouts all count as a mismatch.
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
            .and_then(|input| validate(PATTERNS, Some(&input)))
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
pub(crate) fn whole_matches(pattern: &str, values: &[&str]) -> Option<Vec<bool>> {
    let input = serde_json::to_vec(&(pattern, values)).ok()?;
    if input.len() > MAX_INPUT {
        return None;
    }
    let out: Value = serde_json::from_str(&validate(WHOLE, Some(&input))?).ok()?;
    let matches: Vec<bool> = serde_json::from_value(out.get("matches")?.clone()).ok()?;
    (matches.len() == values.len()).then_some(matches)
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
}
