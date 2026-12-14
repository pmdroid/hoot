use super::apps::{Summary, label};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;
pub(crate) fn valid(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
}
pub(super) async fn read(
    client: &super::Client,
    key: &str,
    project: &str,
    identifier: Option<&str>,
) -> Result<Summary> {
    let (key, writer) = credentials(key)?;
    if identifier.is_none()
        && let Some(writer) = writer.filter(|w| *w != key)
    {
        linear(
            &super::apps::send(request(&client.http, writer, project, None)?).await?,
            project,
            None,
        )?;
    }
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

fn credentials(key: &str) -> Result<(&str, Option<&str>)> {
    // Only the encrypted OAuth loader can supply a Bearer header. Dashboard keys exclude spaces.
    if key.starts_with("Bearer ") {
        return Ok((key, Some(key)));
    }
    let (reader, writer) = key
        .split_once(':')
        .map_or((key, None), |(r, w)| (r, Some(w)));
    ensure!(
        !reader.is_empty()
            && writer.is_none_or(|w| !w.is_empty() && !w.contains(':') && w != reader),
        "invalid Linear keys"
    );
    Ok((reader, writer))
}
fn pull(url: &str) -> bool {
    let Some(path) = url.strip_prefix("https://github.com/") else {
        return false;
    };
    let parts: Vec<_> = path.split('/').collect();
    matches!(parts.as_slice(),[owner,repo,"pull",number] if [owner,repo].iter().all(|s|!s.is_empty()&& !s.starts_with('.')&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b"._-".contains(&b)))&&number.parse::<u64>().is_ok_and(|n| n>0&&n.to_string()==*number))
}
fn matching_id(nodes: &Value, field: &str, value: &str) -> Result<String> {
    let mut matches = nodes
        .as_array()
        .context("missing options")?
        .iter()
        .filter(|n| {
            n[field]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(value))
        });
    let id = label(&matches.next().context("unknown selection")?["id"])?;
    ensure!(valid(id) && matches.next().is_none(), "ambiguous selection");
    Ok(id.into())
}
fn mutation(a: &crate::tools::Action, t: &Value, project: &str) -> Result<(&'static str, Value)> {
    use crate::tools::Action::*;
    ensure!(t["project"] == project, "wrong project");
    Ok(match a {
        Create(c) => (
            "issueCreate",
            json!({"query":"mutation($input:IssueCreateInput!){issueCreate(input:$input){success issue{id identifier url title project{id} team{key} state{name}}}}","variables":{"input":{"teamId":t["team_id"],"projectId":project,"title":c.title,"description":c.description}}}),
        ),
        Comment(c) => (
            "commentCreate",
            json!({"query":"mutation($input:CommentCreateInput!){commentCreate(input:$input){success comment{issue{id identifier url title project{id} team{key} state{name}}}}}","variables":{"input":{"issueId":t["issue_id"],"body":c.body}}}),
        ),
        Status(_) => (
            "issueUpdate",
            json!({"query":"mutation($id:String!,$input:IssueUpdateInput!){issueUpdate(id:$id,input:$input){success issue{id identifier url title project{id} team{key} state{name}}}}","variables":{"id":t["issue_id"],"input":{"stateId":t["state_id"]}}}),
        ),
        _ => anyhow::bail!("unexpected action"),
    })
}
pub(super) async fn query(
    client: &super::Client,
    key: &str,
    project: &str,
    a: &crate::tools::Action,
    commit: Option<&Value>,
) -> Result<Summary> {
    use crate::tools::Action::*;
    ensure!(valid(project) && a.valid(), "invalid scope");
    let (reader, writer) = credentials(key)?;
    let send = |key: &str, body: Value| {
        super::apps::send(
            client
                .http
                .post("https://api.linear.app/graphql")
                .header("Authorization", key)
                .json(&body),
        )
    };
    let summary = |data| {
        Ok(Summary {
            data,
            link: String::new(),
        })
    };
    if let Some(target) = commit {
        let (op, body) = mutation(a, target, project)?;
        let res = send(writer.context("missing writer")?, body).await?;
        let result = &res["data"][op];
        ensure!(
            res["errors"].is_null() && result["success"] == true,
            "mutation failed"
        );
        let issue = if op == "commentCreate" {
            &result["comment"]["issue"]
        } else {
            &result["issue"]
        };
        ensure!(
            if let Create(c) = a {
                issue["team"]["key"] == c.team
            } else {
                issue["id"] == target["issue_id"]
            },
            "wrong destination"
        );
        return linear(
            &json!({"data":{"issues":{"nodes":[issue]}}}),
            project,
            Some(label(&issue["identifier"])?),
        );
    }
    match a {
        Projects(_) | Create(_) => {
            let res=send(reader,json!({"query":"query($p:String!){project(id:$p){id name teams(first:50){nodes{id key}}}}","variables":{"p":project}})).await?;
            let p = &res["data"]["project"];
            ensure!(
                res["errors"].is_null() && p["id"] == project,
                "project unavailable"
            );
            let teams = &p["teams"]["nodes"];
            if let Create(c) = a {
                return summary(
                    json!({"project":project,"team_id":matching_id(teams,"key",&c.team)?}),
                );
            }
            summary(
                json!({"name":label(&p["name"])?,"teams":teams.as_array().context("teams")?.iter().map(|t|label(&t["key"])).collect::<Result<Vec<_>>>()?}),
            )
        }
        Search(q) => {
            let res=send(reader,json!({"query":"query($p:ID!,$q:String!){issues(first:10,filter:{project:{id:{eq:$p}},title:{containsIgnoreCase:$q}}){nodes{id identifier url title project{id} team{key} state{name}}}}","variables":{"p":project,"q":q.query}})).await?;
            ensure!(res["errors"].is_null(), "search unavailable");
            let mut rows = vec![];
            for i in res["data"]["issues"]["nodes"]
                .as_array()
                .context("issues")?
                .iter()
                .take(10)
            {
                let mut row = linear(
                    &json!({"data":{"issues":{"nodes":[i]}}}),
                    project,
                    Some(label(&i["identifier"])?),
                )?;
                row.data["url"] = json!(row.link);
                rows.push(row.data);
            }
            summary(json!(rows))
        }
        Comment(_) | Status(_) | Follow(_) => {
            let id = match a {
                Comment(c) => &c.identifier,
                Status(s) => &s.identifier,
                Follow(f) => &f.identifier,
                _ => unreachable!(),
            };
            let res=send(reader,json!({"query":"query($id:String!){issue(id:$id){id identifier title url project{id} team{key states(first:50){nodes{id name}}} state{name type} attachments(first:20){nodes{url}}}}","variables":{"id":id}})).await?;
            ensure!(res["errors"].is_null(), "issue unavailable");
            let i = &res["data"]["issue"];
            let mut row = linear(&json!({"data":{"issues":{"nodes":[i]}}}), project, Some(id))?;
            row.data = json!({"project":project,"issue_id":i["id"],"identifier":id});
            if let Status(s) = a {
                row.data["state_id"] = json!(matching_id(
                    &i["team"]["states"]["nodes"],
                    "name",
                    &s.status
                )?);
            }
            if let Follow(_) = a {
                let mut prs = i["attachments"]["nodes"]
                    .as_array()
                    .context("attachments")?
                    .iter()
                    .filter_map(|x| x["url"].as_str())
                    .filter(|s| pull(s))
                    .collect::<Vec<_>>();
                prs.sort_unstable();
                prs.dedup();
                row.data["prs"] = json!(prs);
                row.data["state"] = json!(label(&i["state"]["name"])?);
                row.data["type"] = json!(label(&i["state"]["type"])?);
            }
            Ok(row)
        }
        _ => anyhow::bail!("unsupported action"),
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

    #[test]
    fn credentials_and_mutations_stay_separate() {
        use crate::tools::{Action, Comment, Create, Status};
        assert_eq!(
            credentials("reader:writer").unwrap(),
            ("reader", Some("writer"))
        );
        for bad in [":writer", "reader:reader", "reader:", "a:b:c"] {
            assert!(credentials(bad).is_err())
        }
        let target = json!({"project":"p","team_id":"t","issue_id":"i","state_id":"s"});
        for (action, key, expected) in [
            (
                Action::Comment(Comment {
                    identifier: "ENG-1".into(),
                    body: "new body".into(),
                }),
                "commentCreate",
                json!({"input":{"issueId":"i","body":"new body"}}),
            ),
            (
                Action::Create(Create {
                    team: "ENG".into(),
                    title: "title".into(),
                    description: "body".into(),
                }),
                "issueCreate",
                json!({"input":{"teamId":"t","projectId":"p","title":"title","description":"body"}}),
            ),
            (
                Action::Status(Status {
                    identifier: "ENG-1".into(),
                    status: "Done".into(),
                }),
                "issueUpdate",
                json!({"id":"i","input":{"stateId":"s"}}),
            ),
        ] {
            let (op, req) = mutation(&action, &target, "p").unwrap();
            assert_eq!(op, key);
            assert_eq!(req["variables"], expected);
            assert!(mutation(&action, &target, "other").is_err());
        }
        assert!(pull("https://github.com/owner/repo/pull/42"));
        assert!(!pull("https://github.com/owner/repo/pull/42?private"));
        assert!(!pull("https://example.org/owner/repo/pull/42"));
    }
}
