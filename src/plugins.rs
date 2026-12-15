//! Synchronous steps from trusted, embedded plugin bundles. Each call gets a
//! fresh heap with no host functions, module loader, timers or credentials.
//! QuickJS runs in process. These limits do not isolate hostile native code.
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, ensure};
use rquickjs::{Context, Function, Runtime};
use serde_json::Value;
use tokio::sync::Semaphore;

// `BUNDLES` lists every reviewed `plugins/<id>` bundle and, in test builds,
// `FIXTURE_BUNDLES` the SDK fixtures. `build.rs` discovers and writes both.
include!(concat!(env!("OUT_DIR"), "/bundles.rs"));

const HEAP: usize = 32 * 1024 * 1024;
const MAX_INPUT: usize = 2 * 1024 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;
const LIMIT: Duration = Duration::from_secs(1);
static SLOTS: Semaphore = Semaphore::const_new(4);

// No JavaScript exception, input or source text may enter host diagnostics.
fn execute(source: &'static str, input: Vec<u8>) -> rquickjs::Result<Option<String>> {
    let deadline = Instant::now() + LIMIT;
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(HEAP);
    runtime.set_max_stack_size(512 * 1024);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        ctx.eval::<(), _>(source)?;
        let run: Function = ctx.globals().get("hootRun")?;
        let result: rquickjs::Value = run.call((ctx.json_parse(input)?,))?;
        let json = ctx.json_stringify(result)?;
        json.map(|s| s.to_string()).transpose()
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

/// Execute one step. Only the host can interpret its result and authorize I/O.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn run(source: &'static str, input: Value) -> Result<Value> {
    let input = serde_json::to_vec(&input)?;
    ensure!(input.len() <= MAX_INPUT, "plugin input too large");
    let slot = SLOTS.acquire().await?;
    tokio::task::spawn_blocking(move || {
        // Retain the slot even if the caller abandons this blocking task.
        let _slot = slot;
        let output = execute(source, input)
            .ok()
            .flatten()
            .ok_or_else(|| anyhow!("plugin execution failed"))?;
        ensure!(output.len() <= MAX_OUTPUT, "plugin output too large");
        let result: Value =
            serde_json::from_str(&output).map_err(|_| anyhow!("invalid plugin output"))?;
        ensure!(result.is_object(), "plugin result must be an object");
        Ok(result)
    })
    .await
    .map_err(|_| anyhow!("plugin worker failed"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            let result = run(source, input.clone()).await?;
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
            let error = run(source, Value::Null).await.unwrap_err();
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
        assert!(run(source, Value::Null).await.is_err());
    }
}
