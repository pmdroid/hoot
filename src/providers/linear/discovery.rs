//! Linear resolves visibility on each call. Cursors belong to Linear and are
//! passed as GraphQL variables, never used as destinations.
use super::{label, valid};
use crate::tools::{Create, Directory};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const PROJECTS: &str = r#"query HootProjects($filter:ProjectFilter,$after:String) {
  projects(first:20,after:$after,filter:$filter) {
    nodes { id name status { name } teams(first:10) { nodes { key } pageInfo { hasNextPage } } }
    pageInfo { hasNextPage endCursor }
  }
}"#;
const TEAMS: &str = r#"query HootTeams($filter:TeamFilter,$after:String) {
  teams(first:30,after:$after,filter:$filter) {
    nodes { id name key }
    pageInfo { hasNextPage endCursor }
  }
}"#;
const DETAILS: &str = r#"query HootProject($filter:ProjectFilter) {
  projects(first:6,filter:$filter) {
    nodes { id name status { name } startDate targetDate
      teams(first:50) { nodes { id key } pageInfo { hasNextPage } }
    }
    pageInfo { hasNextPage endCursor }
  }
}"#;

pub(super) fn directory(d: &Directory, teams: bool) -> Value {
    let filter = d.query.as_ref().map(|q| {
        if teams {
            json!({"or":[{"name":{"containsIgnoreCase":q}},{"key":{"eqIgnoreCase":q}}]})
        } else {
            json!({"name":{"containsIgnoreCase":q}})
        }
    });
    json!({"query":if teams{TEAMS}else{PROJECTS},"variables":{"after":d.after,"filter":filter}})
}
pub(super) fn select(project: Option<&str>) -> Value {
    let filter = project.map(|p| {
        if valid(p) {
            json!({"id":{"eq":p}})
        } else {
            json!({"name":{"eqIgnoreCase":p}})
        }
    });
    json!({"query":DETAILS,"variables":{"filter":filter}})
}
fn uuid(v: &Value) -> Result<&str> {
    let id = label(v)?;
    ensure!(valid(id), "invalid Linear ID");
    Ok(id)
}
fn more(connection: &Value) -> Result<bool> {
    connection["pageInfo"]["hasNextPage"]
        .as_bool()
        .context("missing pagination")
}
fn project(p: &Value) -> Result<Value> {
    let teams = &p["teams"];
    let keys = teams["nodes"]
        .as_array()
        .context("missing teams")?
        .iter()
        .map(|t| label(&t["key"]))
        .collect::<Result<Vec<_>>>()?;
    Ok(
        json!({"id":uuid(&p["id"])?,"name":label(&p["name"])?,"status":label(&p["status"]["name"])?,"teams":keys,"more_teams":more(teams)?}),
    )
}
pub(super) fn page(data: &Value, teams: bool) -> Result<Value> {
    let field = if teams { "teams" } else { "projects" };
    let conn = &data[field];
    let cursor = if more(conn)? {
        Some(label(&conn["pageInfo"]["endCursor"])?)
    } else {
        None
    };
    let mut rows = vec![];
    for node in conn["nodes"].as_array().context("missing directory")? {
        rows.push(if teams {
            json!({"id":uuid(&node["id"])?,"name":label(&node["name"])?,"key":label(&node["key"])?})
        } else {
            project(node)?
        });
    }
    Ok(json!({(field):rows,"next_cursor":cursor}))
}

// A missing or non-unique selection is a question, never a proposal.
pub(super) fn resolve(
    data: &Value,
    selector: Option<&str>,
    create: Option<&Create>,
) -> Result<Value> {
    let conn = &data["projects"];
    let nodes = conn["nodes"].as_array().context("missing projects")?;
    if nodes.len() != 1 || more(conn)? {
        let options = nodes
            .iter()
            .map(|p| Ok(format!("{} ({})", label(&p["name"])?, uuid(&p["id"])?)))
            .collect::<Result<Vec<_>>>()?;
        let question = if options.is_empty() {
            "I couldn’t find a matching Linear project. Which accessible project should I use?"
                .to_owned()
        } else {
            format!(
                "Which Linear project should I use? Please specify a name or ID. Matches include {}",
                options.join(", ")
            )
        };
        return Ok(json!({"clarification":question}));
    }
    let p = &nodes[0];
    let mut details = project(p)?;
    if let Some(s) = selector {
        ensure!(
            p["id"] == s || label(&p["name"])?.to_lowercase() == s.to_lowercase(),
            "wrong project"
        );
    }
    let Some(c) = create else {
        details["start_date"] = json!(p["startDate"].as_str());
        details["target_date"] = json!(p["targetDate"].as_str());
        return Ok(details);
    };
    let teams = details["teams"].as_array().context("teams")?;
    let team = match &c.team {
        Some(key) if teams.iter().any(|k| k == key) => key.as_str(),
        None if teams.len() == 1 && details["more_teams"] == false => label(&teams[0])?,
        _ => {
            return Ok(
                json!({"clarification":format!("Which team should own the issue in {}? Visible team keys: {}",label(&p["name"])?,details["teams"])}),
            );
        }
    };
    let team_id = super::matching_id(&p["teams"]["nodes"], "key", team)?;
    Ok(json!({"project":p["id"],"project_name":p["name"],"team":team,"team_id":team_id}))
}
