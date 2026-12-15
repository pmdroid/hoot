//! Host boundary for the bundled Linear plugin. Keep the installed credential,
//! endpoint and decision to execute a write outside JavaScript.
use super::apps::Summary;
use crate::{
    diag::{Class, Fault},
    tools::Action,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

static PLUGIN: crate::plugins::Bundle = crate::plugins::Bundle {
    id: "linear",
    source: include_str!(concat!(env!("OUT_DIR"), "/linear.js")),
};
pub(crate) const WORKSPACE: &str = "workspace";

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
        // HTTP 200 can still carry GraphQL errors, with or without partial data.
        if !res["errors"].is_null() || !res["data"].is_object() {
            let class = if res["data"].is_object() {
                Class::GraphqlPartial
            } else {
                Class::GraphqlErrors
            };
            return Err(Fault::new(class, "Linear rejected query").into());
        }
        let data = res["data"].take();
        if matches!(operation, "issueCreate" | "issueUpdate" | "commentCreate") {
            ensure!(
                data[operation]["success"] == true,
                Fault::new(Class::WriteRejected, "mutation rejected")
            );
        }
        Ok(data)
    })
    .await
}

// The planner cannot choose an endpoint, grant itself a write, add calls
// after a mutation, or classify a mutation as a retryable read.
fn allowed(operation: &str, args: &Value, step: usize) -> Option<(&'static str, bool)> {
    if !args["target"].is_null() {
        return match (operation, step) {
            ("Create", 0) => Some(("issueCreate", true)),
            ("Comment", 0) => Some(("commentCreate", true)),
            ("Status", 0) => Some(("issueUpdate", true)),
            _ => None,
        };
    }
    let project = !args["input"]["project"].is_null();
    let label = match (operation, step) {
        ("access", 0) => "access",
        ("issue", 0) => "issue",
        ("Projects", 0) => "projects",
        ("Teams", 0) => "teams",
        ("GetProject", 0) => "project",
        ("OpenIssues", 0) => "open_issues",
        ("Create", 0) if !project => "team",
        ("Create", 0) => "project",
        ("Search", 0) if project => "project",
        ("Search", 0) => "search",
        ("Search", 1) if project => "search",
        ("Comment" | "Status" | "Follow", 0) => "target",
        _ => return None,
    };
    Some((label, false))
}

fn authorize(request: &Value, expected: &str, write: bool) -> Result<()> {
    let doc = request["query"].as_str().context("missing document")?;
    ensure!(request["operation"] == expected, "unexpected operation");
    if write {
        ensure!(
            doc.starts_with("mutation(") && doc.contains(&format!("{{{expected}(")),
            "wrong mutation"
        );
    } else {
        ensure!(
            doc.starts_with("query ") && !doc.contains("mutation"),
            "expected a read"
        );
    }
    Ok(())
}

async fn invoke(
    client: &super::Client,
    credential: &str,
    operation: &str,
    args: Value,
) -> Result<Summary> {
    let mut results = Vec::<Value>::new();
    loop {
        let input = json!({"operation":operation,"args":args,"results":results});
        let start = std::time::Instant::now();
        let plan = crate::plugins::run(&PLUGIN, input).await?;
        if let Some(done) = plan.get("done") {
            let summary = (|| {
                ensure!(plan.get("request").is_none(), "ambiguous plugin step");
                ensure!(
                    args["target"].is_null() || results.len() == 1,
                    "missing mutation receipt"
                );
                Ok(Summary {
                    data: done.get("data").context("missing result")?.clone(),
                    link: done["link"].as_str().context("missing link")?.into(),
                })
            })();
            return super::rest::contract(&PLUGIN, start, summary);
        }
        let checked = (|| {
            let (expected, write) =
                allowed(operation, &args, results.len()).context("unexpected plugin request")?;
            let request = &plan["request"];
            authorize(request, expected, write)?;
            let mut body = json!({"query":request["query"]});
            if let Some(vars) = request.get("variables") {
                ensure!(vars.is_object(), "invalid variables");
                body["variables"] = vars.clone();
            }
            Ok((expected, body))
        })();
        let (expected, body) = super::rest::contract(&PLUGIN, start, checked)?;
        results.push(graphql(client, credential, expected, body).await?);
    }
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
        return invoke(client, reader, "issue", json!({"identifier":id})).await;
    }
    let org = invoke(client, reader, "access", json!({})).await?;
    if let Some(writer) = writer.filter(|w| *w != reader) {
        ensure!(
            invoke(client, writer, "access", json!({})).await?.data == org.data,
            "writer belongs to another workspace"
        );
    }
    Ok(Summary {
        data: Value::Null,
        link: String::new(),
    })
}

pub(super) async fn query(
    client: &super::Client,
    key: &str,
    scope: &str,
    action: &Action,
    commit: Option<&Value>,
) -> Result<Summary> {
    ensure!(
        scope == WORKSPACE && action.provider() == "linear" && action.valid(),
        "invalid scope"
    );
    let (reader, writer) = credentials(key)?;
    let credential = match commit {
        Some(target) => {
            ensure!(target.is_object() && action.writes(), "invalid commit");
            writer.context("missing writer")?
        }
        None => reader,
    };
    // Use the same externally tagged action stored in confirmed proposals.
    let tagged = serde_json::to_value(action)?;
    let (operation, input) = tagged
        .as_object()
        .and_then(|obj| obj.iter().next())
        .context("missing action")?;
    let args = json!({"input":input,"target":commit});
    invoke(client, credential, operation, args).await
}

#[cfg(test)]
mod tests;
