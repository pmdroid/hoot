//! Fixed read-only queries. Model input can identify an issue, never a destination.
use super::Client;
use crate::Operation;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum Target {
    Linear(String),
    Datadog(String),
}

pub struct Summary {
    pub data: Value,
    pub link: String,
}

impl Target {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Linear(_) => "linear",
            Self::Datadog(_) => "datadog",
        }
    }
    pub fn operation(&self) -> Operation {
        match self {
            Self::Linear(_) => Operation::LinearRead,
            Self::Datadog(_) => Operation::DatadogRead,
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Linear(id) | Self::Datadog(id) => id,
        }
    }
    pub fn valid(&self) -> bool {
        match self {
            Self::Linear(id) => {
                Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == *id)
            }
            Self::Datadog(id) => monitor(id).is_ok(),
        }
    }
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

pub fn issue_key(id: &str) -> Result<(&str, i32)> {
    let (team, n) = id.split_once('-').context("invalid identifier")?;
    let number = n.parse::<i32>()?;
    ensure!(
        (1..=32).contains(&team.len())
            && team
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && number > 0
            && number.to_string() == n,
        "invalid identifier"
    );
    Ok((team, number))
}

fn label(v: &Value) -> Result<&str> {
    let s = v.as_str().context("missing label")?;
    ensure!(
        !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control),
        "invalid label"
    );
    Ok(s)
}

fn linear(data: &Value, project: &str, identifier: Option<&str>) -> Result<Summary> {
    ensure!(data["errors"].is_null(), "Linear rejected query");
    let Some(id) = identifier else {
        ensure!(data["data"]["project"]["id"] == project, "wrong project");
        return Ok(Summary {
            data: Value::Null,
            link: String::new(),
        });
    };
    let nodes = data["data"]["issues"]["nodes"]
        .as_array()
        .context("missing issues")?;
    let [issue] = nodes.as_slice() else {
        anyhow::bail!("issue unavailable")
    };
    ensure!(
        issue["project"]["id"] == project
            && issue["identifier"] == id
            && issue["team"]["key"] == issue_key(id)?.0,
        "wrong scope"
    );
    let uuid = Uuid::parse_str(label(&issue["id"])?)?;
    ensure!(!uuid.is_nil(), "missing issue id");
    let url = url::Url::parse(label(&issue["url"])?)?;
    let path: Vec<_> = url.path().split('/').collect();
    ensure!(
        url.origin().ascii_serialization() == "https://linear.app"
            && path.len() >= 4
            && path[2] == "issue"
            && path[3] == id
            && path[1]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && !path[1].is_empty(),
        "invalid issue link"
    );
    Ok(Summary {
        data: json!({"source":"linear","identifier":id,"title":label(&issue["title"])?,"state":label(&issue["state"]["name"])?}),
        link: format!("https://linear.app/{}/issue/{id}", path[1]),
    })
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

impl Client {
    pub(super) async fn read_app(
        &self,
        key: &str,
        target: &Target,
        identifier: Option<&str>,
    ) -> Result<Summary> {
        ensure!(target.valid(), "invalid target");
        let _slot = self.slots.try_acquire()?;
        let request = match target {
            Target::Linear(project) => {
                let body = if let Some(id) = identifier {
                    let (team, number) = issue_key(id)?;
                    json!({"query":"query HootIssue($project: ID!, $team: String!, $number: Float!) { issues(first: 2, filter: {project: {id: {eq: $project}}, team: {key: {eq: $team}}, number: {eq: $number}}) { nodes { id identifier title url state { name } team { key } project { id } } } }","variables":{"project":project,"team":team,"number":number}})
                } else {
                    json!({"query":"query HootProject($project: String!) { project(id: $project) { id } }","variables":{"project":project}})
                };
                self.http
                    .post("https://api.linear.app/graphql")
                    .header("Authorization", key)
                    .json(&body)
            }
            Target::Datadog(value) => {
                let (site, id) = monitor(value)?;
                let (api, app) = key.split_once(':').context("missing Datadog credentials")?;
                ensure!(
                    !api.is_empty() && !app.is_empty() && !app.contains(':'),
                    "invalid keys"
                );
                self.http
                    .get(format!("https://api.{site}/api/v1/monitor/{id}"))
                    .header("DD-API-KEY", api)
                    .header("DD-APPLICATION-KEY", app)
            }
        };
        let data = super::receive(
            request.send(),
            256 * 1024,
            std::time::Duration::from_secs(12),
        )
        .await?;
        match target {
            Target::Linear(project) => linear(&data, project, identifier),
            Target::Datadog(value) => {
                let (site, id) = monitor(value)?;
                datadog(&data, site, id)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linear_checks_project_team_and_key_and_omits_private_fields() {
        let mut response = json!({"data":{"issues":{"nodes":[{"id":Uuid::new_v4(),"identifier":"ENG-42","title":"Fix timeout","state":{"name":"Done"},"project":{"id":"project"},"team":{"key":"ENG"},"url":"https://linear.app/hoot/issue/ENG-42/title","description":"private"}]}}});
        let summary = linear(&response, "project", Some("ENG-42")).unwrap();
        assert_eq!(summary.link, "https://linear.app/hoot/issue/ENG-42");
        assert!(!summary.data.to_string().contains("private"));
        assert!(linear(&response, "other", Some("ENG-42")).is_err());
        assert!(linear(&response, "project", Some("ENG-43")).is_err());
        response["data"]["issues"]["nodes"][0]["team"]["key"] = json!("QA");
        assert!(linear(&response, "project", Some("ENG-42")).is_err());
    }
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
}
