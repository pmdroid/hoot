use super::apps::{Summary, label};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;
pub(super) fn valid(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
}
pub(super) async fn read(
    client: &super::Client,
    key: &str,
    project: &str,
    identifier: Option<&str>,
) -> Result<Summary> {
    let req = request(&client.http, key, project, identifier)?;
    linear(&super::apps::send(req).await?, project, identifier)
}
fn request(
    http: &reqwest::Client,
    key: &str,
    project: &str,
    identifier: Option<&str>,
) -> Result<reqwest::RequestBuilder> {
    ensure!(valid(project), "invalid project");
    let body = if let Some(id) = identifier {
        let (team, number) = issue_key(id)?;
        json!({"query":"query HootIssue($project: ID!, $team: String!, $number: Float!) { issues(first: 2, filter: {project: {id: {eq: $project}}, team: {key: {eq: $team}}, number: {eq: $number}}) { nodes { id identifier title url state { name } team { key } project { id } } } }","variables":{"project":project,"team":team,"number":number}})
    } else {
        json!({"query":"query HootProject($project: String!) { project(id: $project) { id } }","variables":{"project":project}})
    };
    Ok(http
        .post("https://api.linear.app/graphql")
        .header("Authorization", key)
        .json(&body))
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
    fn sends_only_project_and_identifier_variables_to_graphql() {
        let client = reqwest::Client::new();
        let project = "11111111-2222-4333-8444-555555555555";
        for issue in [None, Some("ENG-42")] {
            let request = request(&client, "synthetic", project, issue)
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(request.url().as_str(), "https://api.linear.app/graphql");
            assert_eq!(request.method(), reqwest::Method::POST);
            assert_eq!(request.headers()["authorization"], "synthetic");
            let body: Value =
                serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            let expected = if issue.is_some() {
                json!({"project":project,"number":42,"team":"ENG"})
            } else {
                json!({"project":project})
            };
            assert_eq!(body["variables"], expected);
            assert!(body["query"].as_str().unwrap().starts_with("query "));
            assert!(!body.to_string().contains("synthetic"));
        }
        for malformed in [
            "ENG-1/2",
            "ENG-0",
            "ENG--1",
            "ENG-42 OR true",
            "ENG-999999999999",
        ] {
            assert!(request(&client, "synthetic", project, Some(malformed)).is_err());
        }
    }
    #[test]
    fn empty_or_partial_response_is_never_a_success() {
        let project = json!({"data":{"project":{"id":"a"}}});
        assert!(linear(&project, "a", None).is_ok());
        assert!(linear(&project, "b", None).is_err());
        assert!(
            linear(
                &json!({"errors":[{"message":"private"}],"data":project["data"]}),
                "a",
                None
            )
            .is_err()
        );
        assert!(linear(&json!({"data":{"issues":{"nodes":[]}}}), "a", Some("ENG-1")).is_err());
    }
}
