//! Synchronous steps from trusted, embedded plugin bundles. Each call gets a
//! fresh heap with no host functions, module loader, timers or credentials.
//! QuickJS runs in process. These limits do not isolate hostile native code.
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
    with_planner(source, |_, _| Ok(())).map_err(|_| anyhow::anyhow!("invalid plugin entry point"))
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
    checks.is_empty()
        || serde_json::to_vec(checks)
            .ok()
            .filter(|input| input.len() <= MAX_INPUT)
            .and_then(|input| execute(PATTERNS, input).ok().flatten())
            .is_some_and(|out| out == "true")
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
    let out: Value = serde_json::from_str(&execute(WHOLE, input).ok()??).ok()?;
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
    let input = serde_json::to_vec(&input)?;
    ensure!(
        input.len() <= MAX_INPUT,
        Fault::new(Class::TooLarge, "plugin input too large")
    );
    let slot = SLOTS.acquire().await?;
    tokio::task::spawn_blocking(move || {
        // Retain the slot even if the caller abandons this blocking task.
        let _slot = slot;
        let started = Instant::now();
        let output = match execute(&source, input) {
            Ok(Some(output)) => output,
            Ok(None) => anyhow::bail!(Fault::new(Class::PluginOutput, "plugin execution failed")),
            Err(_) => {
                let class = if started.elapsed() >= LIMIT {
                    Class::PluginTimeout
                } else {
                    Class::PluginException
                };
                anyhow::bail!(Fault::new(class, "plugin execution failed"))
            }
        };
        ensure!(
            output.len() <= MAX_OUTPUT,
            Fault::new(Class::PluginOutput, "plugin output too large")
        );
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
        if result.is_err() {
            tracing::warn!(event="plugin.run",plugin=%self.id,outcome="error","planner failed");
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
    async fn interrupts_runaway_scripts() {
        let source = "globalThis.hootRun = () => { while (true) {} }";
        assert!(run(bundle(source), Value::Null).await.is_err());
    }
}
