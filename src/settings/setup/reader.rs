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

#[async_trait]
impl Reads for Pg {
    fn serves(&self, plugin: &str) -> bool {
        (plugin == providers::connection::id()
            || plugin == settings::regional_id()
            || matches!(plugin, "github" | "sentry"))
            && broker::Registry::bundled().get(plugin).is_ok()
    }

    async fn read(
        &self,
        plugin: &str,
        operation: &str,
        options: &Map<String, Value>,
        credentials: Option<&Fields>,
    ) -> Result<Value> {
        let app = &self.0;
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
        let mut fields = Fields::new();
        let mut params = json!({});
        let mut query = json!({});
        let body = Value::Null;
        let mut op = operation.to_owned();
        let mut owner = None;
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
            ("github", "setup_repositories") => {
                let w = settings::workspace(app).await?;
                let key = Zeroizing::new(settings::secret(app, plugin).await?);
                let client = providers::new(app.http.clone());
                #[cfg(test)]
                let client = {
                    let mut c = client;
                    c.github_endpoint = app.setup.endpoint.clone();
                    c
                };
                let (header, installation) =
                    providers::github::installation::authorize(&client, &key, &w.github_owner)
                        .await?;
                if let Some(id) = installation {
                    op = "setup_user_repositories".into();
                    params = json!({"installation":id});
                }
                owner = Some(w.github_owner);
                fields.insert(
                    "api_key".into(),
                    bytes(header.strip_prefix("Bearer ").context("missing token")?),
                );
                query = json!({"per_page":limit,"page":options.get("page").and_then(Value::as_u64).unwrap_or(1)});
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
            ("sentry", "setup_organizations" | "setup_projects" | "setup_environments") => {
                fields.insert(
                    "api_key".into(),
                    bytes(field(credentials.context("missing token")?, "api_key")?),
                );
                for name in ["org", "project"] {
                    if let Some(value) = options.get(name) {
                        params[name] = value.clone();
                    }
                }
                query = json!({"per_page":limit});
                if let Some(cursor) = options.get("cursor") {
                    query["cursor"] = cursor.clone();
                }
            }
            _ => bail!("unsupported setup operation"),
        }
        let call = json!({"operation":op,"params":params,"query":query,"body":body});
        let (data, links) = broker
            .bundled_setup_read(plugin, &op, call, &fields)
            .await?;
        match plugin {
            "github" => {
                let login = owner.context("missing owner")?;
                ensure!(
                    data["repositories"]
                        .as_array()
                        .context("missing repositories")?
                        .iter()
                        .all(|r| r["owner"]["login"]
                            .as_str()
                            .is_some_and(|o| o.eq_ignore_ascii_case(&login))),
                    "unexpected repository"
                );
                Ok(data)
            }
            "sentry" => {
                let cursor = providers::sentry::next_cursor(&links)?;
                ensure!(
                    data.as_array().context("invalid list")?.len() <= limit as usize,
                    "truncated list"
                );
                Ok(json!({"rows":data,"cursor":cursor}))
            }
            _ => Ok(data),
        }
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
