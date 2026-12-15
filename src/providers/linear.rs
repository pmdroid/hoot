//! Host boundary for the bundled Linear plugin. Keep the installed credential,
//! endpoint and decision to execute a write outside JavaScript.
use super::apps::Summary;
use crate::{
    broker::{graphql, manifest::Access},
    tools::Action,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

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

async fn invoke(
    client: &super::Client,
    key: &str,
    operation: &str,
    args: Value,
) -> Result<Summary> {
    let access = if args["target"].is_null() {
        Access::Read
    } else {
        Access::Write
    };
    graphql::invoke(
        &client.http,
        "linear",
        key,
        operation,
        args,
        access,
        #[cfg(test)]
        client.linear_endpoint.as_deref(),
    )
    .await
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
