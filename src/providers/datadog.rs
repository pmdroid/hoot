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
}
