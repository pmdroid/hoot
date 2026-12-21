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
        app.http.clone(),
    );
    #[cfg(test)]
    let broker = match &app.setup.endpoint {
        Some(base) => broker.with_rewrite(base),
        None => broker,
    };
    Ok(broker)
}

#[async_trait]
impl Reads for Pg {
    fn serves(&self, plugin: &str) -> bool {
        broker::Registry::bundled().get(plugin).is_ok_and(|d| {
            d.connection.is_some()
                || plugin == providers::connection::id()
                || plugin == settings::regional_id()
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
        let mut fields = Fields::new();
        let params = json!({});
        let query = json!({});
        let body = Value::Null;
        let op = operation.to_owned();
        let limit = options.get("limit").and_then(Value::as_u64).unwrap_or(50);
        ensure!((1..=100).contains(&limit), "invalid limit");
        let mut broker = broker;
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
            (p, op)
                if p == settings::regional_id()
                    && app
                        .setup
                        .registry
                        .entry(p)
                        .and_then(|entry| entry.test_operation())
                        == Some(op) =>
            {
                let approval = broker::approvals()
                    .get(plugin)
                    .context("unapproved plugin")?;
                ensure!(
                    !approval.legacy_fields.is_empty(),
                    "unsupported setup operation"
                );
                let keys = credentials.context("missing keys")?;
                broker = broker.scoped(&json!({"site":field(keys,"site")?}));
                for name in &approval.legacy_fields {
                    fields.insert(name.clone(), bytes(field(keys, name)?));
                }
            }
            _ => bail!("unsupported setup operation"),
        }
        let call = json!({"operation":op,"params":params,"query":query,"body":body});
        let (data, _) = broker
            .bundled_setup_read(plugin, &op, call, &fields)
            .await?;
        Ok(data)
    }
}

pub(super) fn supplement(
    entry: &super::manifest::Entry,
    keys: &mut Fields,
    checked: &super::values::Validated,
) {
    if let Some(site) = checked.values.get("site").and_then(Value::as_str) {
        keys.insert("site".into(), bytes(site));
    }
    if let Some(field) = super::shared::regional_secret(entry)
        && let Some(secret) = checked.private.get(field)
        && let Some(name) = broker::approvals()
            .get(&entry.id)
            .and_then(|a| a.legacy_fields.get(1))
    {
        keys.insert(name.clone(), secret.clone());
    }
}
