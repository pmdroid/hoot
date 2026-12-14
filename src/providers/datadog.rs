use super::apps::{Summary, label};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
pub(super) fn valid(id: &str) -> bool {
    monitor(id).is_ok()
}
pub(super) async fn read(client: &super::Client, key: &str, value: &str) -> Result<Summary> {
    let (site, id) = monitor(value)?;
    let req = request(&client.http, key, value)?;
    datadog(&super::apps::send(req).await?, site, id)
}
fn request(http: &reqwest::Client, key: &str, value: &str) -> Result<reqwest::RequestBuilder> {
    let (site, id) = monitor(value)?;
    let (api, app) = key.split_once(':').context("missing Datadog credentials")?;
    ensure!(
        !api.is_empty() && !app.is_empty() && !app.contains(':'),
        "invalid keys"
    );
    Ok(http
        .get(format!("https://api.{site}/api/v1/monitor/{id}"))
        .header("DD-API-KEY", api)
        .header("DD-APPLICATION-KEY", app))
}
fn monitor(target: &str) -> Result<(&str, u64)> {
    let (site, id) = target.split_once('/').context("invalid monitor")?;
    ensure!(
        matches!(
            site,
            "datadoghq.com"
                | "datadoghq.eu"
                | "us3.datadoghq.com"
                | "us5.datadoghq.com"
                | "ap1.datadoghq.com"
                | "ap2.datadoghq.com"
        ),
        "invalid site"
    );
    let id = if let Some((number, _)) = id.split_once('/') {
        scope(target)?;
        number
    } else {
        id
    };
    let number = id.parse::<u64>()?;
    ensure!(number > 0 && number.to_string() == id, "invalid monitor");
    Ok((site, number))
}

fn datadog(data: &Value, site: &str, id: u64) -> Result<Summary> {
    ensure!(data["id"].as_u64() == Some(id), "wrong monitor");
    let host = if site == "datadoghq.com" || site == "datadoghq.eu" {
        format!("app.{site}")
    } else {
        site.to_owned()
    };
    Ok(Summary {
        data: json!({"source":"datadog","monitor":id,"name":label(&data["name"])?,"state":label(&data["overall_state"])?,"state_changed_at":data["overall_state_modified"].as_str().filter(|s|chrono::DateTime::parse_from_rfc3339(s).is_ok())}),
        link: format!("https://{host}/monitors/{id}"),
    })
}

fn scope(value: &str) -> Result<(&str, &str, &str)> {
    let parts: Vec<_> = value.split('/').collect();
    let [site, _, service, env] = parts.as_slice() else {
        anyhow::bail!("set service and environment")
    };
    for tag in [service, env] {
        ensure!(
            (1..=60).contains(&tag.len())
                && tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid tag"
        );
    }
    Ok((site, service, env))
}
fn project(data: &Value, kind: &str, service: &str, env: &str) -> Result<Value> {
    use anyhow::Context;
    ensure!(
        data["errors"].is_null() && data["error"].is_null() && data["meta"]["status"] != "timeout",
        "failed lookup"
    );
    let mut rows = vec![];
    let short = |v: &Value| v.as_str().map(|s| s.chars().take(100).collect::<String>());
    match kind {
        "monitors" => {
            for m in data.as_array().context("monitors")?.iter().take(10) {
                let tags = m["tags"].as_array().context("monitor tags")?;
                if !tags.contains(&json!(format!("service:{service}")))
                    || !tags.contains(&json!(format!("env:{env}")))
                {
                    continue;
                }
                rows.push(json!({"id":m["id"].as_u64().context("monitor id")?,"name":label(&m["name"])?.chars().take(100).collect::<String>(),"state":label(&m["overall_state"])?}));
            }
        }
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
                ensure!(a["service"] == service, "wrong service");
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
                rows.push(json!({
                  "id":short(&item["id"]), "time":short(&a["timestamp"]).or_else(||short(&a["start_timestamp"])),
                  "end":short(&a["end_timestamp"]), "status":short(&a["status"]), "service":service,
                  "span_id":short(&a["span_id"]),"parent_id":short(&a["parent_id"]),"type":short(&a["type"]),
                  "trace_id":short(&a["trace_id"]).or_else(||short(&b["trace_id"])),
                  "http_status":b["http"]["status_code"].as_u64(),"error_kind":short(&b["error"]["kind"])
                }));
            }
        }
    }
    Ok(json!(rows))
}
pub(super) async fn query(
    client: &super::Client,
    key: &str,
    value: &str,
    action: &crate::tools::Action,
) -> Result<Summary> {
    use crate::tools::Action::*;
    monitor(value)?;
    let (site, service, env) = scope(value)?;
    let (api, app) = key.split_once(':').context("keys")?;
    let base = format!("https://api.{site}/api");
    let host = if site.starts_with("datadoghq.") {
        format!("app.{site}")
    } else {
        site.to_owned()
    };
    let now = chrono::Utc::now().timestamp();
    let tags = format!("service:{service},env:{env}");
    let (req, kind, path) = match action {
        Monitors(_) => (
            client.http.get(format!("{base}/v1/monitor")).query(&[
                ("tags", tags.as_str()),
                ("page", "0"),
                ("page_size", "10"),
            ]),
            "monitors",
            "monitors/manage",
        ),
        Metrics(m) => {
            let query = format!("{}:{}{{{tags}}}", m.aggregation, m.metric);
            (
                client.http.get(format!("{base}/v1/query")).query(&[
                    ("from", (now - i64::from(m.minutes) * 60).to_string()),
                    ("to", now.to_string()),
                    ("query", query),
                ]),
                "metrics",
                "metric/explorer",
            )
        }
        Logs(w) | Traces(w) => {
            let spans = matches!(action, Traces(_));
            let (endpoint, kind, path) = if spans {
                ("spans", "traces", "apm/traces")
            } else {
                ("logs", "logs", "logs")
            };
            let words = if w.query.is_empty() {
                String::new()
            } else if spans && w.query.bytes().all(|b| b.is_ascii_hexdigit()) && w.query.len() >= 16
            {
                format!("trace_id:{}", w.query)
            } else {
                format!("\"{}\"", w.query)
            };
            let filter = format!("service:{service} env:{env} {words}");
            (client.http.post(format!("{base}/v2/{endpoint}/events/search")).json(&json!({"filter":{"query":filter,"from":format!("now-{}m",w.minutes),"to":"now"},"sort":"-timestamp","page":{"limit":10}})),kind,path)
        }
        _ => anyhow::bail!("unsupported"),
    };
    let data = super::apps::send(
        req.header("DD-API-KEY", api)
            .header("DD-APPLICATION-KEY", app),
    )
    .await?;
    Ok(Summary {
        link: format!("https://{host}/{path}"),
        data: json!({"source":"datadog","type":kind,"service":service,"environment":env,"as_of_unix":now,"rows":project(&data,kind,service,env)?}),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn datadog_checks_site_and_monitor_and_omits_messages() {
        for bad in [
            "example.com/45",
            "datadoghq.com/0",
            "datadoghq.com/45?full=true",
        ] {
            assert!(monitor(bad).is_err());
        }
        let data = json!({"id":45,"overall_state":"Alert","name":"Latency","message":"private"});
        let summary = datadog(&data, "datadoghq.eu", 45).unwrap();
        assert_eq!(summary.link, "https://app.datadoghq.eu/monitors/45");
        assert!(!summary.data.to_string().contains("private"));
        assert!(datadog(&data, "datadoghq.eu", 44).is_err());
    }

    #[test]
    fn sends_separate_headers_to_the_selected_regional_endpoint() {
        let http = reqwest::Client::new();
        for site in [
            "datadoghq.com",
            "datadoghq.eu",
            "us3.datadoghq.com",
            "us5.datadoghq.com",
            "ap1.datadoghq.com",
            "ap2.datadoghq.com",
        ] {
            let req = request(&http, "api:application", &format!("{site}/42"))
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(req.method(), reqwest::Method::GET);
            assert_eq!(
                req.url().as_str(),
                format!("https://api.{site}/api/v1/monitor/42")
            );
            assert_eq!(req.headers()["dd-api-key"], "api");
            assert_eq!(req.headers()["dd-application-key"], "application");
            assert!(req.body().is_none());
        }
        for key in ["api", ":app", "api:", "a:b:c"] {
            assert!(request(&http, key, "datadoghq.com/42").is_err());
        }
    }
    #[test]
    fn missing_state_fails_and_no_data_stays_distinct_from_healthy() {
        let mut data = json!({"id":42,"name":"Checkout"});
        assert!(datadog(&data, "datadoghq.com", 42).is_err());
        data["overall_state"] = json!("No Data");
        let result = datadog(&data, "us3.datadoghq.com", 42).unwrap();
        assert_eq!(result.data["state"], "No Data");
        assert_eq!(result.link, "https://us3.datadoghq.com/monitors/42");
    }

    #[test]
    fn scoped_queries_limit_fields_and_enforce_tags() {
        assert!(valid("datadoghq.eu/123/api/prod"));
        for bad in [
            "datadoghq.eu/123/*/prod",
            "datadoghq.eu/123/api/",
            "datadoghq.eu/123/api/prod/extra",
        ] {
            assert!(!valid(bad))
        }
        let data = json!({"data":[{"id":"e","attributes":{"service":"api","tags":["env:prod"],"message":"private","env":"prod","trace_id":"123","custom":{"token":"secret"}}}]});
        for kind in ["logs", "traces"] {
            let rows = project(&data, kind, "api", "prod").unwrap();
            assert_eq!(rows[0]["trace_id"], "123");
            assert!(!rows.to_string().contains("private"));
            assert!(!rows.to_string().contains("secret"));
            assert!(project(&data, kind, "api", "dev").is_err());
        }
        let metrics = json!({"series":[{"pointlist":[[1,3],[2,null],[3,2]]}]});
        assert_eq!(
            project(&metrics, "metrics", "api", "prod").unwrap()[0]["samples"],
            2
        );
        let monitors = json!([{"tags":["env:dev","service:api"]}]);
        assert_eq!(
            project(&monitors, "monitors", "api", "prod").unwrap(),
            json!([])
        );
    }
}
