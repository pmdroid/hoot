use super::{Reads, store::Pg, values::Fields};
use crate::{broker, providers, settings};
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

pub(super) fn bytes(value: &str) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(value.as_bytes().to_vec())
}
pub(super) fn field<'a>(fields: &'a Fields, name: &str) -> Result<&'a str> {
    let s = std::str::from_utf8(fields.get(name).context("missing credential")?)?;
    ensure!(
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic() && b != b':'),
        "invalid key"
    );
    Ok(s)
}

async fn setup_broker(app: &crate::App, plugin: &str) -> Result<broker::Broker> {
    ensure!(
        !crate::registry::disabled(app, plugin).await?,
        "inactive plugin"
    );
    let broker = broker::Broker::new(
        app.tools.registry.clone(),
        std::sync::Arc::new(settings::grants::PgStore(app.clone())),
        app.egress.clone(),
    );
    #[cfg(test)]
    let broker = match &app.setup.endpoint {
        Some(base) => broker.with_rewrite(base),
        None => broker,
    };
    Ok(broker)
}

/// Setup discovery on a bundled plugin's own MCP server. The broker runs the
/// planner and pins the tool, destination and protocol version of its call.
fn discovers(plugin: &str, operation: &str) -> bool {
    let registry = broker::Registry::bundled();
    if let Ok(declaration) = registry.get(plugin)
        && declaration.repository.is_some()
        && operation == "setup_validate"
    {
        return declaration.operations.contains_key(operation);
    }
    operation.starts_with("setup_")
        && broker::Registry::bundled()
            .get(plugin)
            .ok()
            .and_then(|d| d.operations.get(operation))
            .is_some_and(|op| {
                op.access == broker::manifest::Access::Read
                    && op.mcp.is_some()
                    && op.mcp_tool.is_some()
            })
}

#[async_trait]
impl Reads for Pg {
    fn plans(&self, plugin: &str, operation: &str) -> bool {
        discovers(plugin, operation)
    }

    fn serves(&self, plugin: &str) -> bool {
        broker::Registry::bundled().get(plugin).is_ok_and(|d| {
            d.connection.is_some()
                || d.repository.is_some()
                || plugin == providers::connection::id()
        })
    }

    async fn connected_test(&self, plugin: &str, account: &str) -> Result<Option<Value>> {
        if broker::Registry::bundled()
            .get(plugin)?
            .connection
            .is_none()
        {
            return Ok(None);
        }
        let app = &self.0;
        let broker = setup_broker(app, plugin).await?;
        let key = Zeroizing::new(settings::secret(app, plugin).await?);
        Ok(Some(
            broker.test_connection(plugin, &key, account).await?.data,
        ))
    }

    async fn read(
        &self,
        plugin: &str,
        operation: &str,
        options: &Map<String, Value>,
        credentials: Option<&Fields>,
    ) -> Result<Value> {
        let app = &self.0;
        let broker = setup_broker(app, plugin).await?;
        let limit = options.get("limit").and_then(Value::as_u64).unwrap_or(50);
        ensure!((1..=100).contains(&limit), "invalid limit");
        if self.plans(plugin, operation) {
            ensure!(
                credentials.is_some() || settings::grants::bundled_repository_oauth(plugin),
                "missing credential"
            );
            return broker
                .setup_read(
                    plugin,
                    broker::SHARED,
                    operation,
                    Value::Object(options.clone()),
                    credentials,
                )
                .await;
        }
        match (plugin, operation) {
            (p, op)
                if p == providers::connection::id()
                    && app.setup.registry.entry(p).and_then(|e| e.test_operation()) == Some(op) =>
            {
                let key = if let Some(keys) = credentials {
                    Zeroizing::new(field(keys, "api_key")?.to_owned())
                } else {
                    let key = Zeroizing::new(settings::secret(app, plugin).await?);
                    ensure!(key.starts_with("Bearer "), "missing grant");
                    key
                };
                return broker
                    .setup_graphql(
                        plugin,
                        operation,
                        &key,
                        json!({"limit":limit,"after":options.get("after")}),
                    )
                    .await;
            }
            _ => bail!("unsupported setup operation"),
        }
    }
}

pub(super) fn supplement(keys: &mut Fields, checked: &super::values::Validated) {
    if let Some(site) = checked.values.get("site").and_then(Value::as_str) {
        keys.insert("site".into(), bytes(site));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pinned_mcp_setup_reads_are_planned_by_the_broker() {
        for (plugin, operation) in [
            ("sentry", "setup_organizations"),
            ("sentry", "setup_projects"),
            ("sentry", "setup_environments"),
            ("sentry", "organizations"),
            ("sentry", "setup_unknown"),
            ("datadog", "setup_validate"),
            ("linear", "setup_teams"),
            ("unknown", "setup_organizations"),
        ] {
            assert!(!discovers(plugin, operation), "{plugin} {operation}");
        }
    }
}
