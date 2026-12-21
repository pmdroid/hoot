//! Bounded GET sequences for reviewed, shared API-key connections. The
//! resource comes exclusively from the grant. Only an administrator testing
//! a candidate key may run without a channel grant.
use super::*;
use crate::{Grant, providers::apps::Summary};
use serde::Deserialize;

mod citations;
pub(crate) use citations::citation;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    fields: Vec<String>,
    all: String,
    pub fixed: String,
    pub domain: String,
    routes: BTreeMap<String, String>,
    constraints: BTreeMap<String, BTreeMap<String, String>>,
    /// Link shapes a read may cite and the label the host shows for each.
    #[serde(default)]
    citations: citations::Citations,
}

pub(crate) fn scope(plugin: &str) -> Option<&'static Scope> {
    approvals().get(plugin)?.scoped.as_ref()
}

impl Scope {
    pub fn supports(&self, grant: &Grant) -> bool {
        let Some(resource) = grant.resource.as_object() else {
            return false;
        };
        let all = self
            .fields
            .iter()
            .all(|key| resource.get(key) == Some(&json!("*")));
        grant.approved
            && grant.connection == SHARED
            && grant.operation == crate::Access::Read
            && resource.len() == self.fields.len()
            && grant
                .capabilities
                .contains(if all { &self.all } else { &self.fixed })
            && !grant
                .capabilities
                .contains(if all { &self.fixed } else { &self.all })
            && self.fields.iter().all(|key| {
                resource
                    .get(key)
                    .and_then(scalar)
                    .is_some_and(|v| all || v != "*")
            })
    }

    fn check(&self, name: &str, op: &Operation, call: &Value, grant: Option<&Grant>) -> Result<()> {
        let mcp = op.method == "POST"
            && op.access == Access::Read
            && op.mcp.as_deref() == Some(super::mcp::AUTO);
        ensure!(
            (op.method == "GET" || mcp)
                && op.access == Access::Read
                && self.routes.get(name) == Some(&op.route),
            "unapproved read"
        );
        if let Some(g) = grant
            && !g.capabilities.contains(&self.all)
        {
            let required = self
                .constraints
                .get(name)
                .context("operation outside grant")?;
            ensure!(!required.is_empty(), "missing constraints");
            for (key, field) in required {
                let (part, param) = key.split_once('.').context("invalid constraint")?;
                ensure!(
                    self.fields.contains(field) && call[part][param] == g.resource[field],
                    "outside grant"
                );
            }
        }
        Ok(())
    }
}

fn exact(value: &mut Value) {
    match value {
        Value::Array(a) => a.iter_mut().for_each(exact),
        Value::Object(o) => o.values_mut().for_each(exact),
        Value::Number(n) if n.as_u64().is_some_and(|v| v > 9_007_199_254_740_991) => {
            *value = json!(n.to_string())
        }
        _ => {}
    }
}

impl Broker {
    pub async fn scoped_read(
        &self,
        plugin: &str,
        operation: &str,
        args: Value,
        grant: Option<&Grant>,
        key: &str,
    ) -> Result<Summary> {
        let policy = scope(plugin).context("unsupported scope")?;
        let declaration = self.registry.get(plugin)?;
        let source = self.planner(plugin).await?;
        let resource = if let Some(g) = grant {
            ensure!(
                self.guard.is_some() && g.plugin == plugin && policy.supports(g),
                "invalid grant"
            );
            g.resource.clone()
        } else {
            json!({})
        };
        let manifest::Credential::ApiKey { fields, headers } = &declaration.credential else {
            bail!("expected API key")
        };
        ensure!(
            fields.len() == 1
                && !key.is_empty()
                && key.len() <= fields[0].max_bytes
                && headers.len() == 1,
            "invalid credential"
        );
        let h = &headers[0];
        let mut input = json!({"operation":operation,"args":args,"resource":resource,"now":chrono::Utc::now().timestamp_millis(),"results":[],"links":[]});
        for count in 0..=120 {
            self.check().await?;
            let mut step = source.run(input.clone()).await?;
            self.accept_step().await?;
            if let Some(done) = step.get_mut("done") {
                let link = done["link"].as_str().context("missing link")?.to_owned();
                if !link.is_empty() {
                    let url = Url::parse(&link)?;
                    ensure!(
                        url.scheme() == "https"
                            && url
                                .host_str()
                                .is_some_and(|s| s.ends_with(&format!(".{}", policy.domain)))
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.port().is_none()
                            && !link.contains(['|', '<', '>']),
                        "invalid citation"
                    );
                }
                done["link"] = json!("");
                return Ok(Summary {
                    data: finished(step)?,
                    link,
                });
            }
            ensure!(count < 120, "read limit");
            let name = step["call"]["operation"]
                .as_str()
                .context("missing operation")?
                .to_owned();
            let op = declaration
                .operations
                .get(&name)
                .context("undeclared operation")?;
            policy.check(&name, op, &step["call"], grant)?;
            let prefix = op.credential_prefix.as_deref().unwrap_or(&h.prefix);
            let auth = [(h.name.clone(), Zeroizing::new(format!("{prefix}{key}")))];
            let plan = Self::validate(
                &self.resource,
                declaration,
                &name,
                op,
                step,
                Value::Null,
                source.clone(),
            )?;
            let (mut value, link) = self.read(&plan, &auth).await?;
            self.check().await?;
            exact(&mut value);
            input["results"].as_array_mut().unwrap().push(value);
            input["links"].as_array_mut().unwrap().push(json!(link));
        }
        bail!("read limit")
    }
}
