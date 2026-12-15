use super::*;
use crate::tools::{Metric, MonitorSearch, Telemetry};
use axum::{Json, Router, body::Bytes, extract::State, http::Request};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

// Datadog responses shared with the Bun tests in plugins/datadog.
const MONITORS: &str = include_str!("../../../plugins/datadog/fixtures/monitors.json");
const METRICS: &str = include_str!("../../../plugins/datadog/fixtures/metrics.json");
const LOGS: &str = include_str!("../../../plugins/datadog/fixtures/logs.json");
const SPANS: &str = include_str!("../../../plugins/datadog/fixtures/spans.json");
const KEY: &str = "api-secret-key:app-secret-key";
// Values in the fixtures and credentials that must stay out of summaries.
const PRIVATE: &[&str] = &[
    "private",
    "secret",
    "4111",
    "@example.org",
    "Bearer",
    "message",
    "tags",
];

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: HashMap<String, String>,
    api_key: String,
    app_key: String,
    body: Value,
}

#[derive(Clone, Default)]
struct Mock {
    responses: Arc<Mutex<HashMap<String, (u16, Value)>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    fn respond(&self, path: &str, status: u16, body: Value) {
        self.responses
            .lock()
            .unwrap()
            .insert(path.into(), (status, body));
    }
    fn last(&self) -> Seen {
        self.seen.lock().unwrap().last().cloned().unwrap()
    }
    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

async fn handle(
    State(mock): State<Mock>,
    req: Request<axum::body::Body>,
) -> impl axum::response::IntoResponse {
    let (parts, body) = req.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let header = |name| {
        parts
            .headers
            .get(name)
            .map_or(String::new(), |v| v.to_str().unwrap().to_owned())
    };
    let path = parts.uri.path().to_owned();
    mock.seen.lock().unwrap().push(Seen {
        method: parts.method.to_string(),
        path: path.clone(),
        query: url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect(),
        api_key: header("DD-API-KEY"),
        app_key: header("DD-APPLICATION-KEY"),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let (status, body) = mock
        .responses
        .lock()
        .unwrap()
        .get(&path)
        .cloned()
        .unwrap_or((404, json!({"errors":["Not found"]})));
    (reqwest::StatusCode::from_u16(status).unwrap(), Json(body))
}

async fn serve() -> Result<(super::super::Client, Mock, tokio::task::JoinHandle<()>)> {
    let mock = Mock::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = super::super::new(reqwest::Client::builder().no_proxy().build()?);
    client.datadog_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let app = Router::new().fallback(handle).with_state(mock.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Ok((client, mock, server))
}

fn fixture(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

fn telemetry(query: &str, service: Option<&str>, env: Option<&str>) -> Telemetry {
    Telemetry {
        minutes: 30,
        query: query.into(),
        service: service.map(Into::into),
        environment: env.map(Into::into),
    }
}

fn private(summary: &Summary) {
    let text = summary.data.to_string();
    for value in PRIVATE {
        assert!(!text.contains(value), "{value} leaked into {text}");
    }
}

#[test]
fn validate_both_keys_on_selected_site() {
    let client = super::super::new(reqwest::Client::new());
    for bad in [
        "example.org",
        "datadoghq.com/123",
        "datadoghq.com@evil.org",
        "api.datadoghq.com",
        "",
    ] {
        assert!(api(&client, bad).is_err(), "{bad}");
    }
    let base = api(&client, "datadoghq.eu").unwrap();
    let req = |key| request(&client.http, &base, key, Method::GET, "v2/validate_keys");
    let r = req("api:app").unwrap().build().unwrap();
    assert_eq!(
        r.url().as_str(),
        "https://api.datadoghq.eu/api/v2/validate_keys"
    );
    assert_eq!(r.headers()["DD-API-KEY"], "api");
    assert_eq!(r.headers()["DD-APPLICATION-KEY"], "app");
    for bad in ["api", ":app", "api:", "api:app:extra"] {
        assert!(req(bad).is_err(), "{bad}");
    }
    for site in [
        "us3.datadoghq.com",
        "us5.datadoghq.com",
        "ap1.datadoghq.com",
        "ap2.datadoghq.com",
        "datadoghq.com",
    ] {
        assert_eq!(api(&client, site).unwrap(), format!("https://api.{site}"));
    }
    assert_eq!(
        link("datadoghq.eu", "logs"),
        "https://app.datadoghq.eu/logs"
    );
    assert_eq!(
        link("us5.datadoghq.com", "apm/traces"),
        "https://us5.datadoghq.com/apm/traces"
    );
}

#[tokio::test]
async fn connection_summary_lists_alerting_monitors_with_both_keys() -> Result<()> {
    let (client, mock, server) = serve().await?;
    mock.respond("/api/v2/validate_keys", 200, json!({"status":"ok"}));
    verify(&client, KEY, "datadoghq.eu").await?;
    assert_eq!(mock.last().api_key, "api-secret-key");
    assert_eq!(mock.last().app_key, "app-secret-key");
    mock.respond("/api/v2/validate_keys", 200, json!({"status":"invalid"}));
    assert!(verify(&client, KEY, "datadoghq.eu").await.is_err());

    mock.respond("/api/v1/monitor/search", 200, fixture(MONITORS));
    let summary = read(&client, KEY, "us3.datadoghq.com").await?;
    let seen = mock.last();
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("GET", "/api/v1/monitor/search")
    );
    assert_eq!(seen.query["query"], "status:alert");
    assert_eq!(seen.query["per_page"], "10");
    assert_eq!(
        (seen.api_key.as_str(), seen.app_key.as_str()),
        ("api-secret-key", "app-secret-key")
    );
    assert_eq!(summary.link, "https://us3.datadoghq.com/monitors/manage");
    assert_eq!(
        summary.data,
        json!({"source":"datadog","total":12,"monitors":[
            {"id":101,"name":"Checkout p99 latency","state":"Alert"},
            {"id":102,"name":"Checkout error rate","state":"Warn"}]})
    );
    private(&summary);

    let search = Action::Monitors(MonitorSearch {
        query: Some("checkout".into()),
    });
    query(&client, KEY, "datadoghq.com", &search).await?;
    assert_eq!(mock.last().query["query"], "checkout");
    let all = Action::Monitors(MonitorSearch { query: None });
    query(&client, KEY, "datadoghq.com", &all).await?;
    assert_eq!(mock.last().query["query"], "");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn log_and_trace_searches_apply_scope_time_and_trace_ids() -> Result<()> {
    let (client, mock, server) = serve().await?;
    mock.respond("/api/v2/logs/events/search", 200, fixture(LOGS));
    mock.respond("/api/v2/spans/events/search", 200, fixture(SPANS));

    let logs = Action::Logs(telemetry("payment timeout", Some("checkout"), Some("prod")));
    let summary = query(&client, KEY, "datadoghq.com", &logs).await?;
    let seen = mock.last();
    assert_eq!(seen.method, "POST");
    assert_eq!(
        seen.body,
        json!({"filter":{"query":"service:checkout env:prod \"payment timeout\"","from":"now-30m","to":"now"},
               "sort":"-timestamp","page":{"limit":10}})
    );
    assert_eq!(summary.link, "https://app.datadoghq.com/logs");
    assert_eq!(summary.data["type"], "logs");
    assert_eq!(summary.data["service"], "checkout");
    assert_eq!(summary.data["environment"], "prod");
    assert_eq!(summary.data["minutes"], 30);
    assert!(summary.data["as_of_unix"].as_i64().unwrap() > 0);
    let row = &summary.data["rows"][0];
    assert_eq!(row["trace_id"], "5f2b9c0e1a3d4b6c");
    assert_eq!(row["http_status"], 504);
    assert_eq!(row["error_kind"], "TimeoutError");
    private(&summary);

    let traces = Action::Traces(telemetry(
        "5f2b9c0e1a3d4b6c",
        Some("checkout"),
        Some("prod"),
    ));
    let summary = query(&client, KEY, "datadoghq.eu", &traces).await?;
    let seen = mock.last();
    assert_eq!(seen.path, "/api/v2/spans/events/search");
    assert_eq!(
        seen.body["filter"]["query"],
        "service:checkout env:prod trace_id:5f2b9c0e1a3d4b6c"
    );
    assert_eq!(summary.link, "https://app.datadoghq.eu/apm/traces");
    assert_eq!(summary.data["rows"][0]["span_id"], "1234567890");
    private(&summary);

    // Unscoped and empty searches match everything in the window.
    query(
        &client,
        KEY,
        "datadoghq.com",
        &Action::Logs(telemetry("", None, None)),
    )
    .await?;
    assert_eq!(mock.last().body["filter"]["query"], "*");
    let short_id = Action::Traces(telemetry("5f2b9c0e", None, Some("prod")));
    query(&client, KEY, "datadoghq.com", &short_id).await?;
    assert_eq!(mock.last().body["filter"]["query"], "env:prod \"5f2b9c0e\"");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn responses_outside_the_requested_scope_are_rejected() -> Result<()> {
    let (client, mock, server) = serve().await?;
    let mut logs = fixture(LOGS);
    mock.respond("/api/v2/logs/events/search", 200, logs.clone());
    mock.respond("/api/v2/spans/events/search", 200, fixture(SPANS));
    for (service, env) in [(Some("billing"), None), (None, Some("staging"))] {
        for action in [
            Action::Logs(telemetry("x", service, env)),
            Action::Traces(telemetry("x", service, env)),
        ] {
            assert!(query(&client, KEY, "datadoghq.com", &action).await.is_err());
        }
    }
    // A log carrying only an env attribute, not the env tag, is out of scope.
    logs["data"][0]["attributes"]["tags"] = json!([]);
    logs["data"][0]["attributes"]["env"] = json!("prod");
    mock.respond("/api/v2/logs/events/search", 200, logs);
    let action = Action::Logs(telemetry("x", None, Some("prod")));
    assert!(query(&client, KEY, "datadoghq.com", &action).await.is_err());

    let metric = |service: Option<&str>, env: Option<&str>| {
        Action::Metrics(Metric {
            service: service.map(Into::into),
            environment: env.map(Into::into),
            minutes: 30,
            metric: "system.cpu.user".into(),
            aggregation: "avg".into(),
        })
    };
    mock.respond("/api/v1/query", 200, fixture(METRICS));
    assert!(
        query(
            &client,
            KEY,
            "datadoghq.com",
            &metric(Some("checkout"), Some("prod"))
        )
        .await
        .is_ok()
    );
    for (service, env) in [(Some("billing"), None), (None, Some("staging"))] {
        let action = metric(service, env);
        assert!(query(&client, KEY, "datadoghq.com", &action).await.is_err());
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn metrics_aggregate_samples_over_the_host_window() -> Result<()> {
    let (client, mock, server) = serve().await?;
    mock.respond("/api/v1/query", 200, fixture(METRICS));
    let action = Action::Metrics(Metric {
        service: Some("checkout".into()),
        environment: Some("prod".into()),
        minutes: 30,
        metric: "system.cpu.user".into(),
        aggregation: "avg".into(),
    });
    let summary = query(&client, KEY, "ap1.datadoghq.com", &action).await?;
    let seen = mock.last();
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("GET", "/api/v1/query")
    );
    assert_eq!(
        seen.query["query"],
        "avg:system.cpu.user{service:checkout,env:prod}"
    );
    let (from, to): (i64, i64) = (seen.query["from"].parse()?, seen.query["to"].parse()?);
    assert_eq!(to - from, 30 * 60);
    assert_eq!(summary.data["as_of_unix"], to);
    assert_eq!(summary.link, "https://ap1.datadoghq.com/metric/explorer");
    assert_eq!(
        summary.data["rows"],
        json!([
            {"samples":3,"latest_ms_value":[1765760580000_u64,8.25],"min":8.25,"max":40},
            {"samples":0,"latest_ms_value":null,"min":null,"max":null}
        ])
    );
    private(&summary);

    let mut many = fixture(METRICS);
    many["series"] = json!(vec![many["series"][0].clone(); 9]);
    mock.respond("/api/v1/query", 200, many);
    let summary = query(&client, KEY, "datadoghq.com", &action).await?;
    assert_eq!(summary.data["rows"].as_array().unwrap().len(), 5);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn result_limits_cap_rows() -> Result<()> {
    let (client, mock, server) = serve().await?;
    let mut monitors = fixture(MONITORS);
    monitors["monitors"] = json!(vec![monitors["monitors"][0].clone(); 15]);
    mock.respond("/api/v1/monitor/search", 200, monitors);
    let summary = read(&client, KEY, "datadoghq.com").await?;
    assert_eq!(summary.data["monitors"].as_array().unwrap().len(), 10);
    let mut logs = fixture(LOGS);
    logs["data"] = json!(vec![logs["data"][0].clone(); 25]);
    mock.respond("/api/v2/logs/events/search", 200, logs);
    let action = Action::Logs(telemetry("x", Some("checkout"), Some("prod")));
    let summary = query(&client, KEY, "datadoghq.com", &action).await?;
    assert_eq!(summary.data["rows"].as_array().unwrap().len(), 10);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn errors_and_timeouts_fail_without_leaking_responses() -> Result<()> {
    let (client, mock, server) = serve().await?;
    let path = "/api/v2/logs/events/search";
    let action = Action::Logs(telemetry("x", None, None));
    for (status, body) in [
        (200, json!({"data":[],"meta":{"status":"timeout"}})),
        (200, json!({"data":[],"errors":["private"]})),
        (200, json!({"error":"private"})),
        (200, json!({"data":"private"})),
        (403, json!({"errors":["Forbidden private"]})),
        (200, json!({"blob":"x".repeat(MAX_RESPONSE)})),
    ] {
        mock.respond(path, status, body);
        let Err(error) = query(&client, KEY, "datadoghq.com", &action).await else {
            panic!("{status} accepted");
        };
        assert!(!format!("{error:#}").contains("private"));
    }
    // Gateway timeouts are retried up to three attempts, then fail.
    mock.respond(path, 504, json!({}));
    let before = mock.count();
    assert!(query(&client, KEY, "datadoghq.com", &action).await.is_err());
    assert_eq!(mock.count() - before, 3);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn invalid_arguments_never_reach_datadog() -> Result<()> {
    let (client, mock, server) = serve().await?;
    for action in [
        Action::Logs(Telemetry {
            minutes: 0,
            ..telemetry("x", None, None)
        }),
        Action::Logs(Telemetry {
            minutes: 1441,
            ..telemetry("x", None, None)
        }),
        Action::Logs(telemetry("x\" OR service:billing", None, None)),
        Action::Traces(telemetry("x", Some("api env:dev"), None)),
        Action::Monitors(MonitorSearch {
            query: Some("x\"y".into()),
        }),
    ] {
        assert!(query(&client, KEY, "datadoghq.com", &action).await.is_err());
    }
    let logs = Action::Logs(telemetry("x", None, None));
    assert!(query(&client, KEY, "evil.example", &logs).await.is_err());
    assert_eq!(mock.count(), 0);
    server.abort();
    Ok(())
}

#[test]
fn host_rejects_terms_and_queries_that_could_widen_scope() {
    assert!(search_term("", false));
    assert!(search_term("\"payment timeout\"", false));
    assert!(search_term("trace_id:5f2b9c0e1a3d4b6c", true));
    for bad in [
        "trace_id:5f2b9c0e1a3d4b6c",
        "*",
        "service:billing",
        "\"x\" OR service:billing",
        "\"\"",
        "\"a\"b\"",
        "\"x",
    ] {
        assert!(!search_term(bad, false), "{bad}");
    }
    for bad in ["trace_id:5f2b", "trace_id:5f2b9c0e1a3d4b6z", "trace_id:*"] {
        assert!(!search_term(bad, true), "{bad}");
    }
    assert!(metric_query("avg:system.cpu.user"));
    for bad in [
        "avg:cpu{env:dev}",
        "p99:cpu",
        "avg:",
        "cpu",
        "avg:cpu,env:dev",
    ] {
        assert!(!metric_query(bad), "{bad}");
    }
}

#[test]
fn summaries_must_match_host_scope_and_limits() {
    let scope = Scope {
        service: Some("checkout"),
        environment: None,
        minutes: 30,
        now: 7,
    };
    let ok = json!({"source":"datadog","type":"logs","service":"checkout","environment":null,"minutes":30,"as_of_unix":7,"rows":[]});
    assert!(bounded(&ok, "logs", &scope).is_ok());
    for (field, value) in [
        ("service", json!("billing")),
        ("environment", json!("prod")),
        ("minutes", json!(1440)),
        ("as_of_unix", json!(8)),
        ("type", json!("traces")),
        ("rows", json!(vec![json!({}); 11])),
    ] {
        let mut bad = ok.clone();
        bad[field] = value;
        assert!(bounded(&bad, "logs", &scope).is_err(), "{field}");
    }
    let mut metrics = ok.clone();
    metrics["type"] = json!("metrics");
    metrics["rows"] = json!(vec![json!({}); 6]);
    assert!(bounded(&metrics, "metrics", &scope).is_err());
    assert!(
        bounded(
            &json!({"monitors":vec![json!({}); 11]}),
            "monitors",
            &Scope::default()
        )
        .is_err()
    );
}

// Two app instances, each with its own client and plugin runtime, serve the
// same Datadog site. The SDK tool examples and the alert default must give
// the same requests and the same sanitized summaries on either one.
#[tokio::test]
async fn two_instances_produce_equivalent_sanitized_projections() -> Result<()> {
    let mut runs = Vec::new();
    for _ in 0..2 {
        let (client, mock, server) = serve().await?;
        mock.respond("/api/v1/monitor/search", 200, fixture(MONITORS));
        mock.respond("/api/v1/query", 200, fixture(METRICS));
        mock.respond("/api/v2/logs/events/search", 200, fixture(LOGS));
        mock.respond("/api/v2/spans/events/search", 200, fixture(SPANS));
        let mut out = Vec::new();
        let alerts = read(&client, KEY, "datadoghq.eu").await?;
        private(&alerts);
        out.push((alerts.link, alerts.data, mock.last().query.clone()));
        for action in [
            Action::Monitors(MonitorSearch {
                query: Some("checkout".into()),
            }),
            Action::Logs(telemetry("timeout", Some("checkout"), Some("prod"))),
            Action::Traces(telemetry(
                "5f2b9c0e1a3d4b6c",
                Some("checkout"),
                Some("prod"),
            )),
            Action::Metrics(Metric {
                service: Some("checkout".into()),
                environment: Some("prod".into()),
                minutes: 30,
                metric: "system.cpu.user".into(),
                aggregation: "avg".into(),
            }),
        ] {
            let mut summary = query(&client, KEY, "datadoghq.eu", &action).await?;
            private(&summary);
            // Only the clock may differ between instances.
            summary.data.as_object_mut().unwrap().remove("as_of_unix");
            let seen = mock.last();
            let mut query = seen.query.clone();
            query.remove("from");
            query.remove("to");
            query.insert("body".into(), seen.body.to_string());
            out.push((summary.link, summary.data, query));
        }
        // The alert default searches alerting monitors, monitor search does not.
        assert_eq!(out[0].2["query"], "status:alert");
        assert_eq!(out[1].2["query"], "checkout");
        assert_ne!(out[0].1, Value::Null);
        runs.push(out);
        server.abort();
    }
    assert_eq!(runs[0], runs[1]);
    Ok(())
}

// A Datadog log search that never answers: each attempt hits the deadline,
// the shared retry policy retries twice and gives up, and the final event is
// a timeout, never an empty result. Planted keys and query text stay out.
#[tokio::test]
async fn timeouts_are_retried_then_logged_without_keys_or_queries() -> Result<()> {
    let _lock = crate::providers::apps::LOG_TEST.lock().await;
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = super::super::new(reqwest::Client::builder().no_proxy().build()?);
    client.datadog_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let hits = Arc::new(Mutex::new(0));
    let seen = hits.clone();
    let app = Router::new().fallback(move || {
        *seen.lock().unwrap() += 1;
        async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            Json(json!({"data": []}))
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let logs = Action::Logs(telemetry("planted-query-text", Some("checkout"), None));
    let result = crate::providers::retry::DEADLINE
        .scope(
            std::time::Duration::from_millis(100),
            query(&client, KEY, "datadoghq.eu", &logs),
        )
        .await;
    server.abort();
    assert!(result.is_err());
    assert_eq!(*hits.lock().unwrap(), 3);
    let retries = log.lines("provider.retry");
    assert_eq!(retries.len(), 3, "{:?}", log.events());
    for (line, decision) in retries.iter().zip(["retry", "retry", "give_up"]) {
        assert!(line.contains(&format!("decision={decision}")), "{line}");
        assert!(line.contains("reason=timeout"), "{line}");
        assert!(line.contains("provider=datadog"), "{line}");
    }
    let request = log.lines("provider.request");
    assert_eq!(request.len(), 1, "{:?}", log.events());
    for field in [
        "provider=datadog",
        "operation=logs",
        "outcome=error",
        "reason=timeout",
        "hint=",
    ] {
        assert!(
            request[0].contains(field),
            "{field} missing in {}",
            request[0]
        );
    }
    assert!(!request[0].contains("empty="));
    log.assert_safe(&["secret-key", "planted-query", "checkout", "http://"]);
    Ok(())
}
