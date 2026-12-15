//! Shared host contract for bundled REST plugins. Each operation is exactly
//! one read: the plugin names the read and picks approved options, the host
//! performs it, then the plugin reduces the response to shareable fields.
//!
//! The provider module keeps everything that touches the network or access:
//! the approved operations, endpoint selection from the validated options,
//! credentials, retries, the response ceiling and the evidence link. A plugin
//! cannot add a read, choose a URL, see a credential or supply a link.
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::{Method, RequestBuilder};
use serde_json::{Map, Value, json};

use super::apps::Summary;

/// Largest response a REST read may hand to a plugin. Plugin input is capped
/// at 2 MiB, which leaves room for the arguments.
pub(crate) const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_TEXT: usize = 256;

/// One read the host approves for a provider.
pub(crate) struct Spec {
    /// Operation name shared by the Rust caller and the plugin handler.
    pub operation: &'static str,
    /// Option names the plugin may set. Any other name is rejected.
    pub options: &'static [&'static str],
    /// Inclusive upper bound for a `limit` option, if `options` allows one.
    pub max_limit: u64,
}

/// A planned read whose options passed validation. Consume it with `finish`.
pub(crate) struct Read {
    plugin: &'static crate::plugins::Bundle,
    input: Value,
    operation: &'static str,
    options: Map<String, Value>,
}

impl Read {
    /// Ask the plugin for its single read. Unknown operations never reach JavaScript.
    pub async fn plan(
        plugin: &'static crate::plugins::Bundle,
        specs: &'static [Spec],
        operation: &str,
        args: Value,
    ) -> Result<Self> {
        let spec = specs
            .iter()
            .find(|s| s.operation == operation)
            .context("unknown REST operation")?;
        ensure!(args.is_object(), "invalid REST arguments");
        let input = json!({"operation": spec.operation, "args": args, "results": []});
        let start = std::time::Instant::now();
        let step = crate::plugins::run(plugin, input.clone()).await?;
        Ok(Self {
            plugin,
            input,
            operation: spec.operation,
            options: contract(plugin, start, planned(step, spec))?,
        })
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }

    /// The validated `limit`, already within `1..=Spec::max_limit`.
    pub fn limit(&self) -> Option<u64> {
        self.options.get("limit").and_then(Value::as_u64)
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.options.get(name).and_then(Value::as_str)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn flag(&self, name: &str) -> Option<bool> {
        self.options.get(name).and_then(Value::as_bool)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn integer(&self, name: &str) -> Option<i64> {
        self.options.get(name).and_then(Value::as_i64)
    }

    /// Replay the response and accept only a final summary. `link` comes from
    /// the host, which builds it from the endpoint it actually called.
    pub async fn finish(mut self, response: Value, link: String) -> Result<Summary> {
        self.input["results"] = Value::Array(vec![response]);
        let start = std::time::Instant::now();
        let step = crate::plugins::run(self.plugin, self.input).await?;
        Ok(Summary {
            data: contract(self.plugin, start, finished(step))?,
            link,
        })
    }
}

/// A step the plugin ran but the host refused is a plugin contract failure.
pub(crate) fn contract<T>(
    plugin: &crate::plugins::Bundle,
    start: std::time::Instant,
    checked: Result<T>,
) -> Result<T> {
    checked.map_err(|e| {
        let class = crate::diag::Class::PluginContract;
        crate::plugins::rejected(plugin, class, start);
        e.context(crate::diag::Fault::new(class, "plugin step rejected"))
    })
}

fn only<'a>(value: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    let obj = value.as_object().filter(|o| o.len() == 1)?;
    obj.get(key)?.as_object()
}

fn option(name: &str, value: &Value, spec: &Spec) -> bool {
    if name == "limit" {
        return value
            .as_u64()
            .is_some_and(|n| (1..=spec.max_limit).contains(&n));
    }
    match value {
        Value::Bool(_) => true,
        Value::Number(n) => n.is_i64(),
        Value::String(s) => s.len() <= MAX_TEXT && !s.chars().any(char::is_control),
        _ => false,
    }
}

// Exactly {"read": {"operation": <spec>, "options": {..approved scalars..}}}.
fn planned(mut step: Value, spec: &Spec) -> Result<Map<String, Value>> {
    let read = only(&step, "read").context("unexpected plugin request")?;
    ensure!(
        read.len() == 2 && read.get("operation").and_then(Value::as_str) == Some(spec.operation),
        "mismatched REST request"
    );
    let options = read
        .get("options")
        .and_then(Value::as_object)
        .context("invalid REST options")?;
    for (name, value) in options {
        ensure!(
            spec.options.contains(&name.as_str()),
            "unapproved REST option"
        );
        ensure!(option(name, value, spec), "invalid REST option");
    }
    match step["read"]["options"].take() {
        Value::Object(options) => Ok(options),
        _ => Err(anyhow!("invalid REST options")),
    }
}

// Exactly {"done": {"data": {..}, "link": ""}}. Any further read is an extra step.
fn finished(mut step: Value) -> Result<Value> {
    let done = only(&step, "done").context("unexpected REST step")?;
    ensure!(
        done.len() == 2 && done.get("link") == Some(&json!("")) && done["data"].is_object(),
        "invalid REST result"
    );
    Ok(step["done"]["data"].take())
}

/// Perform a planned read with the shared retry policy. Only GET requests are
/// retried, and responses above `limit` (at most `MAX_RESPONSE`) are rejected.
pub(crate) async fn fetch(
    provider: &'static str,
    req: RequestBuilder,
    limit: usize,
) -> Result<Value> {
    ensure!(limit <= MAX_RESPONSE, "REST response limit too large");
    let method = req
        .try_clone()
        .context("cannot repeat read")?
        .build()?
        .method()
        .clone();
    ensure!(method == Method::GET, "REST reads must use GET");
    super::retry::read(provider, req, limit).await
}

/// Perform a read-only search that the provider API only offers as a POST
/// with a JSON body, such as Datadog's log and span searches. The provider
/// module names each such endpoint. Only paths ending in `/search` qualify,
/// so a plugin cannot turn this into a write. Retries and the response
/// ceiling match `fetch`.
pub(crate) async fn search(
    provider: &'static str,
    req: RequestBuilder,
    limit: usize,
) -> Result<Value> {
    ensure!(limit <= MAX_RESPONSE, "REST response limit too large");
    let built = req.try_clone().context("cannot repeat read")?.build()?;
    ensure!(
        built.method() == Method::POST && built.url().path().ends_with("/search"),
        "REST searches must POST to a search endpoint"
    );
    super::retry::read(provider, req, limit).await
}

#[cfg(test)]
mod tests;
