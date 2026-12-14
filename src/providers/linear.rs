mod discovery;
use super::apps::{Summary, label};
use crate::tools::Action;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const WORKSPACE: &str = "workspace";
fn valid(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
}

async fn graphql(
    client: &super::Client,
    key: &str,
    operation: &'static str,
    body: Value,
) -> Result<Value> {
    let endpoint = "https://api.linear.app/graphql";
    #[cfg(test)]
    let endpoint = client.linear_endpoint.as_deref().unwrap_or(endpoint);
    let req = client
        .http
        .post(endpoint)
        .header("Authorization", key)
        .json(&body);
    super::apps::logged("linear", operation, req, |mut res| {
        ensure!(
            res["errors"].is_null() && res["data"].is_object(),
            "Linear rejected query"
        );
        let data = res["data"].take();
        if matches!(operation, "issueCreate" | "issueUpdate" | "commentCreate") {
            ensure!(data[operation]["success"] == true, "mutation rejected");
        }
        Ok(data)
    })
    .await
}
fn summary(data: Value) -> Summary {
    Summary {
        data,
        link: String::new(),
    }
}
async fn organization(client: &super::Client, key: &str) -> Result<Uuid> {
    let data=graphql(client,key,"access",json!({"query":"query HootAccess { organization { id } projects(first:1) { nodes { id } } teams(first:1) { nodes { id } } }"})).await?;
    ensure!(
        data["projects"]["nodes"].is_array() && data["teams"]["nodes"].is_array(),
        "directory unavailable"
    );
    let id = Uuid::parse_str(label(&data["organization"]["id"])?)?;
    ensure!(!id.is_nil(), "unknown workspace");
    Ok(id)
}
pub(super) async fn read(
    client: &super::Client,
    key: &str,
    scope: &str,
    identifier: Option<&str>,
) -> Result<Summary> {
    ensure!(scope == WORKSPACE, "unapproved Linear scope");
    let (reader, writer) = credentials(key)?;
    if let Some(id) = identifier {
        issue_key(id)?;
        let data=graphql(client,reader,"issue",json!({"query":"query HootIssue($id:String!){issue(id:$id){id identifier title url state{name} team{key} project{id name}}}","variables":{"id":id}})).await?;
        return issue_summary(&data["issue"], id);
    }
    let org = organization(client, reader).await?;
    if let Some(writer) = writer.filter(|w| *w != reader) {
        ensure!(
            organization(client, writer).await? == org,
            "writer belongs to another workspace"
        );
    }
    Ok(summary(Value::Null))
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

fn issue_summary(issue: &Value, id: &str) -> Result<Summary> {
    if !issue["project"].is_null() {
        ensure!(
            valid(label(&issue["project"]["id"])?) && label(&issue["project"]["name"]).is_ok(),
            "invalid project"
        );
    }
    ensure!(
        issue["identifier"] == id && issue["team"]["key"] == issue_key(id)?.0,
        "wrong issue"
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
        data: json!({"source":"linear","project":issue["project"]["name"],"identifier":id,"title":label(&issue["title"])?,"state":label(&issue["state"]["name"])?}),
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
fn mutation(a: &Action, t: &Value) -> Result<(&'static str, Value)> {
    use Action::*;
    Ok(match a {
        Create(c) => {
            let team = label(&t["team_id"])?;
            ensure!(
                valid(team) && c.team.as_ref().is_none_or(|team| t["team"] == *team),
                "wrong destination"
            );
            let mut input = json!({"teamId":team,"title":c.title});
            if let Some(description) = &c.description {
                input["description"] = json!(description);
            }
            if c.project.is_some() {
                ensure!(valid(label(&t["project"])?), "wrong project");
                input["projectId"] = t["project"].clone();
            } else {
                ensure!(
                    c.team.is_some() && t["project"].is_null(),
                    "missing team destination"
                );
            }
            (
                "issueCreate",
                json!({
                  "query":"mutation($input:IssueCreateInput!){issueCreate(input:$input){success issue{id identifier url title project{id name} team{id key} state{name}}}}",
                  "variables":{"input":input}
                }),
            )
        }
        Comment(c) => (
            "commentCreate",
            json!({
            "query":"mutation($input:CommentCreateInput!){commentCreate(input:$input){success comment{issue{id identifier url title project{id name} team{key} state{name}}}}}",
            "variables":{"input":{"issueId":t["issue_id"],"body":c.body}}
            }),
        ),
        Status(_) => (
            "issueUpdate",
            json!({
            "query":"mutation($id:String!,$input:IssueUpdateInput!){issueUpdate(id:$id,input:$input){success issue{id identifier url title project{id name} team{key} state{name}}}}",
            "variables":{"id":t["issue_id"],"input":{"stateId":t["state_id"]}}
            }),
        ),
        _ => anyhow::bail!("unexpected action"),
    })
}
async fn commit_change(
    client: &super::Client,
    writer: &str,
    action: &Action,
    target: &Value,
) -> Result<Summary> {
    let (op, body) = mutation(action, target)?;
    let data = graphql(client, writer, op, body).await?;
    let result = &data[op];
    ensure!(result["success"] == true, "mutation failed");
    let issue = if op == "commentCreate" {
        &result["comment"]["issue"]
    } else {
        &result["issue"]
    };
    ensure!(
        issue["project"]["id"] == target["project"]
            && if matches!(action, Action::Create(_)) {
                issue["team"]["id"] == target["team_id"] && issue["team"]["key"] == target["team"]
            } else {
                issue["id"] == target["issue_id"]
            },
        "wrong destination"
    );
    issue_summary(issue, label(&issue["identifier"])?)
}
async fn resolve(
    client: &super::Client,
    reader: &str,
    project: Option<&str>,
    create: Option<&crate::tools::Create>,
) -> Result<Value> {
    let data = graphql(client, reader, "project", discovery::select(project)).await?;
    discovery::resolve(&data, project, create)
}
pub(super) async fn query(
    client: &super::Client,
    key: &str,
    scope: &str,
    a: &Action,
    commit: Option<&Value>,
) -> Result<Summary> {
    use Action::*;
    ensure!(scope == WORKSPACE && a.valid(), "invalid scope");
    let (reader, writer) = credentials(key)?;
    if let Some(target) = commit {
        return commit_change(client, writer.context("missing writer")?, a, target).await;
    }
    match a {
        Projects(d) | Teams(d) => {
            let teams = matches!(a, Teams(_));
            let data = graphql(
                client,
                reader,
                if teams { "teams" } else { "projects" },
                discovery::directory(d, teams),
            )
            .await?;
            Ok(summary(discovery::page(&data, teams)?))
        }
        GetProject(p) => Ok(summary(
            resolve(client, reader, Some(&p.project), None).await?,
        )),
        Create(c) if c.project.is_none() => {
            let Some(team) = &c.team else {
                return Ok(summary(
                    json!({"clarification":"Which team key should own the issue? A project is optional."}),
                ));
            };
            let data=graphql(client,reader,"team",json!({
                "query":"query HootTeam($key:String!){teams(first:2,filter:{key:{eq:$key}}){nodes{id key}}}",
                "variables":{"key":team}
            })).await?;
            let nodes = data["teams"]["nodes"].as_array().context("teams")?;
            if nodes.is_empty() {
                return Ok(summary(
                    json!({"clarification":"Which visible Linear team key should I use?"}),
                ));
            }
            let id = matching_id(&data["teams"]["nodes"], "key", team)?;
            Ok(summary(json!({"team":team,"team_id":id,"project":null})))
        }
        OpenIssues(q) => {
            let open = ["triage", "backlog", "unstarted", "started"];
            let mut filter = json!({"state":{"type":{"in":open}}});
            if let Some(team) = &q.team {
                filter["team"] = json!({"key":{"eq":team}});
            }
            let data=graphql(client,reader,"open_issues",json!({
                "query":"query HootOpen($filter:IssueFilter!,$after:String){issues(first:10,after:$after,filter:$filter){nodes{id identifier url title project{id name} team{key} state{name type}} pageInfo{hasNextPage endCursor}}}",
                "variables":{"filter":filter,"after":q.after}
            })).await?;
            let conn = &data["issues"];
            let mut rows = vec![];
            for i in conn["nodes"].as_array().context("issues")? {
                ensure!(
                    open.contains(&label(&i["state"]["type"])?)
                        && q.team.as_ref().is_none_or(|key| i["team"]["key"] == *key),
                    "wrong issue scope"
                );
                rows.push(issue_summary(i, label(&i["identifier"])?)?.data);
            }
            let page = &conn["pageInfo"];
            let next = if page["hasNextPage"].as_bool().context("pagination")? {
                Some(label(&page["endCursor"])?)
            } else {
                None
            };
            Ok(summary(json!({"issues":rows,"next_cursor":next})))
        }
        Create(c) => Ok(summary(
            resolve(client, reader, c.project.as_deref(), Some(c)).await?,
        )),
        Search(q) => {
            let mut filter = json!({"title":{"containsIgnoreCase":q.query}});
            let mut selected = None;
            if let Some(name) = q.project.as_deref() {
                let project = resolve(client, reader, Some(name), None).await?;
                if project["clarification"].is_string() {
                    return Ok(summary(project));
                }
                filter["project"] = json!({"id":{"eq":project["id"]}});
                selected = Some(project["id"].clone());
            }
            let data=graphql(client,reader,"search",json!({
 "query":"query HootSearch($filter:IssueFilter!){issues(first:10,filter:$filter){nodes{id identifier url title project{id name} team{key} state{name}} pageInfo{hasNextPage}}}",
 "variables":{"filter":filter}
 })).await?;
            let mut rows = vec![];
            for i in data["issues"]["nodes"]
                .as_array()
                .context("issues")?
                .iter()
                .take(10)
            {
                ensure!(
                    selected.as_ref().is_none_or(|p| i["project"]["id"] == *p),
                    "wrong project"
                );
                let row = issue_summary(i, label(&i["identifier"])?)?;
                rows.push(row.data);
            }
            Ok(summary(
                json!({"issues":rows,"more":data["issues"]["pageInfo"]["hasNextPage"]}),
            ))
        }
        Comment(_) | Status(_) | Follow(_) => {
            let id = match a {
                Comment(c) => &c.identifier,
                Status(s) => &s.identifier,
                Follow(f) => &f.identifier,
                _ => unreachable!(),
            };
            let data=graphql(client,reader,"target",json!({
 "query":"query HootTarget($id:String!){issue(id:$id){id identifier title url project{id name} team{key states(first:50){nodes{id name}}} state{name type} attachments(first:20){nodes{url}}}}",
 "variables":{"id":id}
 })).await?;
            let i = &data["issue"];
            let mut row = issue_summary(i, id)?;
            row.data = json!({"project":i["project"]["id"],"issue_id":i["id"],"identifier":id});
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
mod tests;
