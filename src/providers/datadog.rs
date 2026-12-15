//! Host boundary for the bundled Datadog plugin. The plugin picks a search
//! term and limit and reduces each response to shareable metadata. Rust keeps
//! the regional site, both credential headers, the approved endpoints and
//! methods, the service, environment and time constraints, and the response
//! ceiling.
use super::{
    apps::{Summary, logged},
    rest::{self, Read, Spec},
};
use crate::tools::Action;
use anyhow::{Context, Result, ensure};
use reqwest::Method;
use serde_json::{Value, json};

const PLUGIN: &str = include_str!(concat!(env!("OUT_DIR"), "/datadog.js"));
/// Same ceiling as the previous native adapter.
const MAX_RESPONSE: usize = 256 * 1024;
/// Most monitors, log events or spans a summary may list.
const ROWS: u64 = 10;
/// Most metric series a summary may list.
const SERIES: usize = 5;

const SPECS: &[Spec] = &[
    // Alerting monitors, the default connection summary.
    Spec {
        operation: "alerts",
        options: &["query", "limit"],
        max_limit: ROWS,
    },
    Spec {
        operation: "monitors",
        options: &["query", "limit"],
        max_limit: ROWS,
    },
    Spec {
        operation: "metrics",
        options: &["query"],
        max_limit: 0,
    },
    Spec {
        operation: "logs",
        options: &["term", "limit"],
        max_limit: ROWS,
    },
    Spec {
        operation: "traces",
        options: &["term", "limit"],
        max_limit: ROWS,
    },
];

pub(crate) fn valid(site: &str) -> bool {
    matches!(
        site,
        "datadoghq.com"
            | "datadoghq.eu"
            | "us3.datadoghq.com"
            | "us5.datadoghq.com"
            | "ap1.datadoghq.com"
            | "ap2.datadoghq.com"
    )
}

/// The regional API origin for a validated site.
fn api(client: &super::Client, site: &str) -> Result<String> {
    ensure!(valid(site), "invalid site");
    #[cfg(test)]
    if let Some(base) = &client.datadog_endpoint {
        return Ok(base.clone());
    }
    let _ = client;
    Ok(format!("https://api.{site}"))
}

fn request(
    http: &reqwest::Client,
    base: &str,
    key: &str,
    method: Method,
    path: &str,
) -> Result<reqwest::RequestBuilder> {
    let (api, app) = key.split_once(':').context("missing credentials")?;
    ensure!(
        !api.is_empty() && !app.is_empty() && !app.contains(':'),
        "invalid keys"
    );
    Ok(http
        .request(method, format!("{base}/api/{path}"))
        .header("DD-API-KEY", api)
        .header("DD-APPLICATION-KEY", app))
}

pub(super) async fn verify(client: &super::Client, key: &str, site: &str) -> Result<()> {
    let base = api(client, site)?;
    logged(
        "datadog",
        "validate",
        request(&client.http, &base, key, Method::GET, "v2/validate_keys")?,
        |data| {
            ensure!(data["status"] == "ok", "invalid credentials");
            Ok(data)
        },
    )
    .await?;
    Ok(())
}

fn link(site: &str, path: &str) -> String {
    let prefix = if site.starts_with("datadoghq.") {
        "app."
    } else {
        ""
    };
    format!("https://{prefix}{site}/{path}")
}

/// Alerting monitors for the connection summary. The plugin owns the default.
pub(super) async fn read(client: &super::Client, key: &str, site: &str) -> Result<Summary> {
    execute(client, key, site, "alerts", json!({}), &Scope::default()).await
}

/// Service, environment and time window from validated tool arguments.
#[derive(Default)]
struct Scope<'a> {
    service: Option<&'a str>,
    environment: Option<&'a str>,
    minutes: u32,
    now: i64,
}

impl Scope<'_> {
    fn tags(&self) -> Vec<String> {
        let mut tags = vec![];
        if let Some(s) = self.service {
            tags.push(format!("service:{s}"));
        }
        if let Some(e) = self.environment {
            tags.push(format!("env:{e}"));
        }
        tags
    }
}

pub(super) async fn query(
    client: &super::Client,
    key: &str,
    site: &str,
    action: &Action,
) -> Result<Summary> {
    use Action::*;
    ensure!(action.valid(), "invalid arguments");
    let now = chrono::Utc::now().timestamp();
    let (operation, args, scope) = match action {
        Monitors(m) => ("monitors", json!({"query": m.query}), Scope::default()),
        Metrics(m) => (
            "metrics",
            json!({"metric": m.metric, "aggregation": m.aggregation}),
            Scope {
                service: m.service.as_deref(),
                environment: m.environment.as_deref(),
                minutes: m.minutes,
                now,
            },
        ),
        Logs(w) | Traces(w) => (
            if matches!(action, Traces(_)) {
                "traces"
            } else {
                "logs"
            },
            json!({"query": w.query}),
            Scope {
                service: w.service.as_deref(),
                environment: w.environment.as_deref(),
                minutes: w.minutes,
                now,
            },
        ),
        _ => anyhow::bail!("unsupported"),
    };
    execute(client, key, site, operation, args, &scope).await
}

async fn execute(
    client: &super::Client,
    key: &str,
    site: &str,
    operation: &str,
    mut args: Value,
    scope: &Scope<'_>,
) -> Result<Summary> {
    let base = api(client, site)?;
    let telemetry = matches!(operation, "metrics" | "logs" | "traces");
    if telemetry {
        // The plugin only echoes these into the summary. Rust applies them.
        ensure!((1..=1440).contains(&scope.minutes), "invalid window");
        args["service"] = json!(scope.service);
        args["environment"] = json!(scope.environment);
        args["minutes"] = json!(scope.minutes);
        args["now"] = json!(scope.now);
    }
    let read = Read::plan(PLUGIN, SPECS, operation, args).await?;
    let operation = read.operation();
    let tags = scope.tags();
    let http = &client.http;
    let (req, path) = match operation {
        "alerts" | "monitors" => {
            let limit = read.limit().context("missing limit")?.to_string();
            let query = read.text("query").unwrap_or_default();
            let req = request(http, &base, key, Method::GET, "v1/monitor/search")?
                .query(&[("query", query), ("per_page", &limit)]);
            (req, "monitors/manage")
        }
        "metrics" => {
            let query = read.text("query").unwrap_or_default();
            ensure!(metric_query(query), "invalid metric query");
            let filter = if tags.is_empty() {
                "*".into()
            } else {
                tags.join(",")
            };
            let from = scope.now - i64::from(scope.minutes) * 60;
            let req = request(http, &base, key, Method::GET, "v1/query")?.query(&[
                ("from", from.to_string()),
                ("to", scope.now.to_string()),
                ("query", format!("{query}{{{filter}}}")),
            ]);
            (req, "metric/explorer")
        }
        "logs" | "traces" => {
            let traces = operation == "traces";
            let term = read.text("term").unwrap_or_default();
            ensure!(search_term(term, traces), "invalid search term");
            let mut filters = tags.clone();
            if !term.is_empty() {
                filters.push(term.to_owned());
            }
            let filter = if filters.is_empty() {
                "*".into()
            } else {
                filters.join(" ")
            };
            let (endpoint, path) = if traces {
                ("v2/spans/events/search", "apm/traces")
            } else {
                ("v2/logs/events/search", "logs")
            };
            let body = json!({
                "filter": {"query": filter, "from": format!("now-{}m", scope.minutes), "to": "now"},
                "sort": "-timestamp",
                "page": {"limit": read.limit().context("missing limit")?},
            });
            (
                request(http, &base, key, Method::POST, endpoint)?.json(&body),
                path,
            )
        }
        _ => anyhow::bail!("unsupported"),
    };
    let data = send(operation, req).await?;
    in_scope(&data, operation, scope)?;
    let summary = read.finish(data, link(site, path)).await?;
    bounded(&summary.data, operation, scope)?;
    Ok(summary)
}

// Operation names are compile-time constants. Never log request or response data.
async fn send(operation: &'static str, req: reqwest::RequestBuilder) -> Result<Value> {
    let start = std::time::Instant::now();
    let result = if matches!(operation, "logs" | "traces") {
        rest::search("datadog", req, MAX_RESPONSE).await
    } else {
        rest::fetch("datadog", req, MAX_RESPONSE).await
    };
    tracing::info!(
        provider = "datadog",
        operation,
        elapsed_ms = start.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        "provider request"
    );
    result
}

fn words(s: &str) -> bool {
    !s.trim().is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
}

/// `<aggregation>:<metric>`. Rust appends the scope tags.
fn metric_query(q: &str) -> bool {
    q.split_once(':').is_some_and(|(agg, metric)| {
        matches!(agg, "avg" | "sum" | "max" | "min")
            && (1..=100).contains(&metric.len())
            && metric
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b))
    })
}

/// Empty, a quoted phrase, or a trace ID for span searches. Nothing else can
/// widen the service and environment tags that Rust prepends.
fn search_term(term: &str, traces: bool) -> bool {
    if term.is_empty() {
        return true;
    }
    if let Some(id) = term.strip_prefix("trace_id:") {
        return traces
            && (16..=100).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_hexdigit());
    }
    term.len() >= 3
        && term.starts_with('"')
        && term.ends_with('"')
        && words(&term[1..term.len() - 1])
}

/// Reject a response that contains data outside the requested service or
/// environment before the plugin sees it.
fn in_scope(data: &Value, operation: &str, scope: &Scope) -> Result<()> {
    if scope.service.is_none() && scope.environment.is_none() {
        return Ok(());
    }
    match operation {
        "logs" | "traces" => {
            for item in data["data"].as_array().into_iter().flatten() {
                let a = &item["attributes"];
                if let Some(service) = scope.service {
                    ensure!(a["service"] == service, "wrong service");
                }
                if let Some(env) = scope.environment {
                    let ok = if operation == "traces" {
                        a["env"] == env
                    } else {
                        let tag = format!("env:{env}");
                        a["tags"]
                            .as_array()
                            .is_some_and(|tags| tags.iter().any(|t| t == &tag))
                    };
                    ensure!(ok, "wrong environment");
                }
            }
        }
        "metrics" => {
            let tags = scope.tags();
            for series in data["series"].as_array().into_iter().flatten() {
                let applied: Vec<&str> = series["scope"]
                    .as_str()
                    .context("missing series scope")?
                    .split(',')
                    .collect();
                ensure!(
                    tags.iter().all(|t| applied.contains(&t.as_str())),
                    "wrong metric scope"
                );
            }
        }
        _ => {}
    }
    Ok(())
}

/// Check the summary against the limits and scope Rust applied.
fn bounded(data: &Value, operation: &str, scope: &Scope) -> Result<()> {
    let (field, max) = match operation {
        "alerts" | "monitors" => ("monitors", ROWS as usize),
        "metrics" => ("rows", SERIES),
        _ => ("rows", ROWS as usize),
    };
    let rows = data[field].as_array().context("missing rows")?;
    ensure!(rows.len() <= max, "too many rows");
    if field == "rows" {
        ensure!(
            data["source"] == "datadog"
                && data["type"] == operation
                && data["service"] == json!(scope.service)
                && data["environment"] == json!(scope.environment)
                && data["minutes"] == scope.minutes
                && data["as_of_unix"] == scope.now,
            "summary scope mismatch"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
