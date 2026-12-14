use super::apps::{Summary, label, logged};
use crate::tools::Action;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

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
fn request(
    http: &reqwest::Client,
    key: &str,
    site: &str,
    method: reqwest::Method,
    path: &str,
) -> Result<reqwest::RequestBuilder> {
    ensure!(valid(site), "invalid site");
    let (api, app) = key.split_once(':').context("missing credentials")?;
    ensure!(
        !api.is_empty() && !app.is_empty() && !app.contains(':'),
        "invalid keys"
    );
    Ok(http
        .request(method, format!("https://api.{site}/api/{path}"))
        .header("DD-API-KEY", api)
        .header("DD-APPLICATION-KEY", app))
}
pub(super) async fn verify(client: &super::Client, key: &str, site: &str) -> Result<()> {
    logged(
        "datadog",
        "validate",
        request(
            &client.http,
            key,
            site,
            reqwest::Method::GET,
            "v2/validate_keys",
        )?,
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
fn monitors(data: &Value) -> Result<Value> {
    let mut rows = vec![];
    for m in data["monitors"]
        .as_array()
        .context("missing monitors")?
        .iter()
        .take(10)
    {
        rows.push(json!({"id":m["id"].as_u64().context("id")?,"name":label(&m["name"])?.chars().take(120).collect::<String>(),"state":label(&m["status"])?}));
    }
    Ok(json!({"source":"datadog","total":data["metadata"]["total_count"].as_u64(),"monitors":rows}))
}
async fn search(client: &super::Client, key: &str, site: &str, q: &str) -> Result<Summary> {
    let req = request(
        &client.http,
        key,
        site,
        reqwest::Method::GET,
        "v1/monitor/search",
    )?
    .query(&[("query", q), ("per_page", "10")]);
    let data = logged("datadog", "monitors", req, Ok).await?;
    Ok(Summary {
        data: monitors(&data)?,
        link: link(site, "monitors/manage"),
    })
}
pub(super) async fn read(client: &super::Client, key: &str, site: &str) -> Result<Summary> {
    search(client, key, site, "status:alert").await
}
fn tags(service: &Option<String>, environment: &Option<String>) -> Vec<String> {
    let mut tags = vec![];
    if let Some(s) = service {
        tags.push(format!("service:{s}"));
    }
    if let Some(e) = environment {
        tags.push(format!("env:{e}"));
    }
    tags
}
pub(super) async fn query(
    client: &super::Client,
    key: &str,
    site: &str,
    action: &Action,
) -> Result<Summary> {
    use Action::*;
    use reqwest::Method;
    ensure!(action.valid(), "invalid arguments");
    let now = chrono::Utc::now().timestamp();
    let (req, kind, path, service, env, minutes) = match action {
        Monitors(m) => return search(client, key, site, m.query.as_deref().unwrap_or("")).await,
        Metrics(m) => {
            let tags = tags(&m.service, &m.environment);
            let filter = if tags.is_empty() {
                "*".into()
            } else {
                tags.join(",")
            };
            let query = format!("{}:{}{{{filter}}}", m.aggregation, m.metric);
            let req = request(&client.http, key, site, Method::GET, "v1/query")?.query(&[
                ("from", (now - i64::from(m.minutes) * 60).to_string()),
                ("to", now.to_string()),
                ("query", query),
            ]);
            (
                req,
                "metrics",
                "metric/explorer",
                &m.service,
                &m.environment,
                m.minutes,
            )
        }
        Logs(w) | Traces(w) => {
            let spans = matches!(action, Traces(_));
            let (endpoint, kind, path) = if spans {
                ("v2/spans/events/search", "traces", "apm/traces")
            } else {
                ("v2/logs/events/search", "logs", "logs")
            };
            let mut filters = tags(&w.service, &w.environment);
            if !w.query.is_empty() {
                filters.push(
                    if spans
                        && w.query.bytes().all(|b| b.is_ascii_hexdigit())
                        && w.query.len() >= 16
                    {
                        format!("trace_id:{}", w.query)
                    } else {
                        format!("\"{}\"", w.query)
                    },
                );
            }
            let filter = if filters.is_empty() {
                "*".into()
            } else {
                filters.join(" ")
            };
            let req=request(&client.http,key,site,Method::POST,endpoint)?.json(&json!({"filter":{"query":filter,"from":format!("now-{}m",w.minutes),"to":"now"},"sort":"-timestamp","page":{"limit":10}}));
            (req, kind, path, &w.service, &w.environment, w.minutes)
        }
        _ => anyhow::bail!("unsupported"),
    };
    let data = logged("datadog", kind, req, Ok).await?;
    Ok(Summary {
        link: link(site, path),
        data: json!({"source":"datadog","type":kind,"service":service,"environment":env,"minutes":minutes,"as_of_unix":now,"rows":project(&data,kind,service.as_deref(),env.as_deref())?}),
    })
}
fn project(data: &Value, kind: &str, service: Option<&str>, env: Option<&str>) -> Result<Value> {
    use anyhow::Context;
    ensure!(
        data["errors"].is_null() && data["error"].is_null() && data["meta"]["status"] != "timeout",
        "failed lookup"
    );
    let mut rows = vec![];
    let short = |v: &Value| v.as_str().map(|s| s.chars().take(100).collect::<String>());
    match kind {
        "metrics" => {
            for s in data["series"].as_array().context("series")?.iter().take(5) {
                let points: Vec<_> = s["pointlist"]
                    .as_array()
                    .context("points")?
                    .iter()
                    .filter_map(|p| Some((p[0].as_f64()?, p[1].as_f64()?)))
                    .collect();
                rows.push(json!({"samples":points.len(),"latest_ms_value":points.last(),"min":points.iter().map(|p|p.1).reduce(f64::min),"max":points.iter().map(|p|p.1).reduce(f64::max)}));
            }
        }
        _ => {
            for item in data["data"].as_array().context("events")?.iter().take(10) {
                let a = &item["attributes"];
                let b = &a["attributes"];
                if let Some(service) = service {
                    ensure!(a["service"] == service, "wrong service");
                }
                if let Some(env) = env {
                    if kind == "traces" {
                        ensure!(a["env"] == env, "wrong environment")
                    } else {
                        ensure!(
                            a["tags"]
                                .as_array()
                                .is_some_and(|tags| tags.contains(&json!(format!("env:{env}")))),
                            "wrong log environment"
                        )
                    }
                }
                rows.push(json!({
                  "id":short(&item["id"]), "time":short(&a["timestamp"]).or_else(||short(&a["start_timestamp"])),
                  "end":short(&a["end_timestamp"]), "status":short(&a["status"]), "service":short(&a["service"]),
                  "span_id":short(&a["span_id"]),"parent_id":short(&a["parent_id"]),"type":short(&a["type"]),
                  "trace_id":short(&a["trace_id"]).or_else(||short(&b["trace_id"])),
                  "http_status":b["http"]["status_code"].as_u64(),"error_kind":short(&b["error"]["kind"])
                }));
            }
        }
    }
    Ok(json!(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_both_keys_on_selected_site() {
        let http = reqwest::Client::new();
        let req = |site| {
            request(
                &http,
                "api:app",
                site,
                reqwest::Method::GET,
                "v2/validate_keys",
            )
        };
        for bad in [
            "example.org",
            "datadoghq.com/123",
            "datadoghq.com@evil.org",
            "",
        ] {
            assert!(req(bad).is_err());
        }
        let r = req("datadoghq.eu").unwrap().build().unwrap();
        assert_eq!(
            r.url().as_str(),
            "https://api.datadoghq.eu/api/v2/validate_keys"
        );
        assert_eq!(r.headers()["DD-API-KEY"], "api");
        assert_eq!(r.headers()["DD-APPLICATION-KEY"], "app");
    }
    #[test]
    fn search_is_bounded_and_accepts_empty_results() {
        assert_eq!(
            monitors(&json!({"monitors":[]})).unwrap()["monitors"],
            json!([])
        );
        let summary=monitors(&json!({"monitors":vec![json!({"id":1,"name":"api","status":"No Data","query":"private"});15]})).unwrap();
        assert_eq!(summary["monitors"].as_array().unwrap().len(), 10);
        assert!(!summary.to_string().contains("private"));
        assert!(monitors(&json!({})).is_err());
    }
    #[test]
    fn scoped_queries_limit_fields_and_enforce_tags() {
        let data = json!({"data":[{"id":"e","attributes":{"service":"api","tags":["env:prod"],"message":"private","env":"prod","trace_id":"123","custom":{"token":"secret"}}}]});
        for kind in ["logs", "traces"] {
            let rows = project(&data, kind, Some("api"), Some("prod")).unwrap();
            assert_eq!(rows[0]["trace_id"], "123");
            assert!(!rows.to_string().contains("private"));
            assert!(!rows.to_string().contains("secret"));
            assert!(project(&data, kind, Some("api"), Some("dev")).is_err());
        }
        let metrics = json!({"series":[{"pointlist":[[1,3],[2,null],[3,2]]}]});
        assert_eq!(
            project(&metrics, "metrics", Some("api"), Some("prod")).unwrap()[0]["samples"],
            2
        );

        assert_eq!(
            project(&data, "logs", None, None).unwrap()[0]["service"],
            "api"
        );
    }
}
