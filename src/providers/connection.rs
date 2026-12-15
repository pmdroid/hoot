//! Host-owned reader/writer pairs for approved GraphQL workflows.
use super::apps::Summary;
use crate::{
    broker::{graphql, manifest::Access},
    tools::Action,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::broker::{self, Registry, manifest::Credential, policy::Approved};

// The legacy schema has a single paired-key slot. Only the independent
// approval can bind it, even if a bundle is absent during an upgrade.
pub(crate) fn id() -> &'static str {
    let mut ids = broker::approvals().plugins.iter().filter_map(|(id, a)| {
        matches!(
            a.credential,
            Some(Approved::HostAuthorization {
                pair_identity: Some(_),
                ..
            })
        )
        .then_some(id.as_str())
    });
    let id = ids.next().unwrap_or_default();
    assert!(ids.next().is_none(), "ambiguous paired credential slot");
    id
}

pub(crate) fn scope() -> Result<String> {
    let registry = Registry::bundled();
    let Credential::HostAuthorization {
        resource,
        pair_identity: Some(_),
        ..
    } = &registry.get(id())?.credential
    else {
        anyhow::bail!("missing shared connection")
    };
    Ok(resource["scope"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing scope")?
        .into())
}

pub(crate) fn credentials(key: &str) -> Result<(&str, Option<&str>)> {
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
        "invalid credential pair"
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
        id(),
        key,
        operation,
        args,
        access,
        #[cfg(test)]
        client.graphql_endpoint.as_deref(),
    )
    .await
}

pub(super) async fn read(
    client: &super::Client,
    key: &str,
    resource: &str,
    identifier: Option<&str>,
) -> Result<Summary> {
    ensure!(resource == scope()?, "unapproved connection scope");
    let (reader, writer) = credentials(key)?;
    let registry = Registry::bundled();
    let declaration = registry.get(id())?;
    if let Some(value) = identifier {
        let mut lookups = declaration
            .operations
            .iter()
            .filter_map(|(name, op)| op.lookup.as_ref().map(|l| (name, &l.argument)));
        let (operation, argument) = lookups.next().context("missing lookup")?;
        ensure!(lookups.next().is_none(), "ambiguous lookup");
        return invoke(client, reader, operation, json!({(argument):value})).await;
    }
    let Credential::HostAuthorization {
        pair_identity: Some(identity),
        ..
    } = &declaration.credential
    else {
        anyhow::bail!("missing identity")
    };
    let org = invoke(client, reader, identity, json!({})).await?;
    ensure!(
        org.data.as_str().is_some_and(|s| !s.is_empty()),
        "missing identity"
    );
    if let Some(writer) = writer.filter(|w| *w != reader) {
        ensure!(
            invoke(client, writer, identity, json!({})).await?.data == org.data,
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
    resource: &str,
    action: &Action,
    commit: Option<&Value>,
) -> Result<Summary> {
    ensure!(
        resource == scope()? && action.provider() == id() && action.valid(),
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
