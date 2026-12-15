use super::{
    apps::{Summary, logged},
    rest::Read,
};
const PLUGIN: &str = include_str!(concat!(env!("OUT_DIR"), "/datadog.js"));
use crate::tools::Action;
use anyhow::{Context, Result, ensure};
use serde_json::json;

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
pub(super) async fn read(client: &super::Client, key: &str, site: &str) -> Result<Summary> {
    execute(
        client,
        key,
        site,
        "monitors",
        json!({"query":"status:alert"}),
    )
    .await
}

pub(super) async fn query(
    client: &super::Client,
    key: &str,
    site: &str,
    action: &Action,
) -> Result<Summary> {
    ensure!(action.valid(), "invalid arguments");
    let (kind, args) = match action {
        Action::Monitors(m) => ("monitors", json!(m)),
        Action::Metrics(m) => ("metrics", json!(m)),
        Action::Logs(w) => ("logs", json!(w)),
        Action::Traces(w) => ("traces", json!(w)),
        _ => anyhow::bail!("unsupported"),
    };
    execute(client, key, site, kind, args).await
}

async fn execute(
    client: &super::Client,
    key: &str,
    site: &str,
    kind: &'static str,
    mut args: serde_json::Value,
) -> Result<Summary> {
    use reqwest::Method;
    let now = chrono::Utc::now().timestamp();
    args["now"] = json!(now);
    let plan = Read::plan(PLUGIN, kind, args.clone()).await?;
    let filter = plan.options["filter"].as_str().context("missing filter")?;
    ensure!(filter.len() <= 512, "oversized filter");
    let minutes = args["minutes"].as_i64().unwrap_or_default();
    let (req, path) = match kind {
        "monitors" => (
            request(&client.http, key, site, Method::GET, "v1/monitor/search")?
                .query(&[("query", filter), ("per_page", &plan.limit(10)?)]),
            "monitors/manage",
        ),
        "metrics" => (
            request(&client.http, key, site, Method::GET, "v1/query")?.query(&[
                ("from", (now - minutes * 60).to_string()),
                ("to", now.to_string()),
                ("query", filter.to_owned()),
            ]),
            "metric/explorer",
        ),
        "logs" | "traces" => {
            let (endpoint, path) = if kind == "logs" {
                ("v2/logs/events/search", "logs")
            } else {
                ("v2/spans/events/search", "apm/traces")
            };
            let limit = plan.limit(10)?.parse::<u32>()?;
            (request(&client.http,key,site,Method::POST,endpoint)?.json(&json!({"filter":{"query":filter,"from":format!("now-{minutes}m"),"to":"now"},"sort":"-timestamp","page":{"limit":limit}})),path)
        }
        _ => anyhow::bail!("unsupported"),
    };
    let data = logged("datadog", kind, req, Ok).await?;
    Ok(Summary {
        data: plan.finish(data).await?,
        link: link(site, path),
    })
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
    async fn monitors(data: &serde_json::Value) -> Result<serde_json::Value> {
        Read::plan(PLUGIN, "monitors", json!({}))
            .await?
            .finish(data.clone())
            .await
    }
    async fn project(
        data: &serde_json::Value,
        kind: &str,
        service: Option<&str>,
        env: Option<&str>,
    ) -> Result<serde_json::Value> {
        let plan=Read::plan(PLUGIN,kind,json!({"service":service,"environment":env,"metric":"cpu","aggregation":"avg","query":""})).await?;
        Ok(plan.finish(data.clone()).await?["rows"].take())
    }
    #[tokio::test]
    async fn search_is_bounded_and_accepts_empty_results() {
        assert_eq!(
            monitors(&json!({"monitors":[]})).await.unwrap()["monitors"],
            json!([])
        );
        let summary=monitors(&json!({"monitors":vec![json!({"id":1,"name":"api","status":"No Data","query":"private"});15]})).await.unwrap();
        assert_eq!(summary["monitors"].as_array().unwrap().len(), 10);
        assert!(!summary.to_string().contains("private"));
        assert!(monitors(&json!({})).await.is_err());
    }
    #[tokio::test]
    async fn scoped_queries_limit_fields_and_enforce_tags() {
        let data = json!({"data":[{"id":"e","attributes":{"service":"api","tags":["env:prod"],"message":"private","env":"prod","trace_id":"123","custom":{"token":"secret"}}}]});
        for kind in ["logs", "traces"] {
            let rows = project(&data, kind, Some("api"), Some("prod"))
                .await
                .unwrap();
            assert_eq!(rows[0]["trace_id"], "123");
            assert!(!rows.to_string().contains("private"));
            assert!(!rows.to_string().contains("secret"));
            assert!(
                project(&data, kind, Some("api"), Some("dev"))
                    .await
                    .is_err()
            );
        }
        let metrics = json!({"series":[{"pointlist":[[1,3],[2,null],[3,2]]}]});
        assert_eq!(
            project(&metrics, "metrics", Some("api"), Some("prod"))
                .await
                .unwrap()[0]["samples"],
            2
        );

        assert_eq!(
            project(&data, "logs", None, None).await.unwrap()[0]["service"],
            "api"
        );
    }
}
