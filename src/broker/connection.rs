//! Bounded, read-only plans for pre-vault shared credentials. Setup can use
//! a candidate key without persisting it. Channel calls use a live guard.
use super::*;
use crate::providers::apps::Summary;
use manifest::{Connection, Credential};

impl Connection {
    pub(super) fn matches(&self, key: &str, value: &str) -> bool {
        self.patterns.get(key).is_some_and(|pattern| {
            crate::plugins::whole_matches_blocking(pattern, &[value]).is_some_and(|v| v == [true])
        })
    }
    pub(super) fn citation(&self, url: &str) -> Option<String> {
        for (op, template) in &self.citations {
            let mut label = self
                .labels
                .get(op)
                .or_else(|| self.labels.get("default"))?
                .clone();
            let mut parts = url.split('/');
            if template.split('/').all(|segment| {
                let Some(actual) = parts.next() else {
                    return false;
                };
                let Some(key) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
                    return actual == segment;
                };
                if !self.matches(key, actual) {
                    return false;
                }
                label = label.replace(segment, actual);
                true
            }) && parts.next().is_none()
            {
                return Some(label);
            }
        }
        None
    }

    pub fn supports(&self, resource: &Value) -> bool {
        resource.as_object().is_some_and(|o| {
            o.len() == 1
                && o.get(&self.resource)
                    .and_then(Value::as_str)
                    .is_some_and(|s| {
                        self.matches(&self.resource, s)
                            && !s.is_empty()
                            && s.len() <= MAX_TEXT
                            && !s.contains(['/', '%', '\\'])
                            && !s.chars().any(char::is_control)
                    })
        })
    }
}

fn decimal(s: &str) -> Result<&str> {
    ensure!(
        s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s),
        "invalid binding"
    );
    Ok(s)
}

pub(crate) fn signed(id: &str, pem: &str, lifetime: i64) -> Result<Zeroizing<String>> {
    let fields = store::Fields::from([
        (
            "issuer".into(),
            Zeroizing::new(decimal(id)?.as_bytes().to_vec()),
        ),
        (
            "private_key".into(),
            Zeroizing::new(pem.as_bytes().to_vec()),
        ),
    ]);
    let jwt = credential::sign(&fields, lifetime)?;
    Ok(Zeroizing::new(format!("Bearer {}", jwt.as_str())))
}

fn binding(raw: &str, lifetime: i64) -> Result<(&str, Zeroizing<String>)> {
    let mut parts = raw
        .strip_prefix("app:")
        .context("invalid binding")?
        .splitn(3, ':');
    let id = parts.next().context("missing issuer")?;
    let target = decimal(parts.next().context("missing target")?)?;
    Ok((
        target,
        signed(id, parts.next().context("missing key")?, lifetime)?,
    ))
}

pub(crate) fn validate(raw: &str) -> Result<()> {
    binding(raw, 540).map(drop)
}

fn reduce(value: &mut Value, omit: &[String]) {
    match value {
        Value::Object(map) => {
            map.retain(|key, _| {
                !omit.iter().any(|k| {
                    k.strip_prefix('*')
                        .map_or(k == key, |suffix| key.ends_with(suffix))
                })
            });
            for v in map.values_mut() {
                reduce(v, omit)
            }
        }
        Value::Array(a) => {
            for v in a {
                reduce(v, omit)
            }
        }
        Value::Number(n) if n.as_u64().is_some_and(|i| i > 9_007_199_254_740_991) => {
            *value = Value::String(n.to_string())
        }
        _ => {}
    }
}

impl Broker {
    async fn exchange(
        &self,
        d: &Declaration,
        c: &Connection,
        key: &str,
        body: &Value,
    ) -> Result<Zeroizing<String>> {
        let Credential::PrivateKey {
            exchange: Some(x),
            lifetime_seconds,
            ..
        } = &d.credential
        else {
            bail!("missing exchange")
        };
        let (target, jwt) = binding(key, *lifetime_seconds)?;
        let url = fill(&x.origin, &x.route, |_| Some(target.into()))?;
        let mut auth = reqwest::header::HeaderValue::from_str(&jwt)?;
        auth.set_sensitive(true);
        let mut req = self
            .http
            .post(self.wire(&url))
            .header("Authorization", auth)
            .header("Accept", "application/json")
            .json(body);
        for (name, value) in &c.headers {
            req = req.header(name, value)
        }
        self.check().await?;
        let data = receive(req, MAX_TOKEN_RESPONSE, Duration::from_secs(15))
            .await
            .map_err(|_| anyhow::Error::from(super::ReadFailure::Denied))?;
        let token = data[&x.token_field]
            .as_str()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
            .context("missing exchanged token")?;
        Ok(Zeroizing::new(format!("Bearer {token}")))
    }

    pub(crate) async fn connected_read(
        &self,
        plugin: &str,
        operation: &str,
        args: Value,
        resource: &Value,
        key: &str,
    ) -> Result<Summary> {
        let d = self.registry.get(plugin)?;
        let c = d.connection.as_ref().context("missing connection")?;
        ensure!(
            c.supports(resource) && d.operations.contains_key(operation) && args.is_object(),
            "unsupported resource"
        );
        let discovery = operation == c.discovery;
        let mode = if discovery {
            "discovery"
        } else if key.starts_with("app:") {
            "exchange"
        } else {
            "oauth"
        };
        ensure!(
            self.runtime.is_none(),
            "shared credentials require an embedded release"
        );
        let source = bundled_source(plugin).context("missing plugin")?;
        let exchange_body = match (mode == "exchange")
            .then(|| c.exchange_extra.get(operation))
            .flatten()
        {
            Some(extra) => super::manifest::merge_exchange_body(&c.exchange_body, extra)?,
            None => c.exchange_body.clone(),
        };
        let mut input = json!({"operation":operation,"args":args,"connection":{"mode":mode,"resource":resource},"results":[]});
        let mut headers = Vec::new();
        for count in 0..=12 {
            self.check().await?;
            let step = crate::plugins::run(&source, input.clone()).await?;
            if step.get("done").is_some() {
                ensure!(count > 0, "empty read");
                let data = finished(step)?;
                let link = if let Some(template) = c.citations.get(operation) {
                    let base = Url::parse(template)?.origin().ascii_serialization();
                    let route = template.strip_prefix(&base).context("invalid citation")?;
                    fill(&base, route, |k| {
                        resource.get(k).or_else(|| args.get(k)).and_then(scalar)
                    })?
                    .to_string()
                } else {
                    String::new()
                };
                return Ok(Summary { data, link });
            }
            let name = step["call"]["operation"]
                .as_str()
                .context("missing operation")?
                .to_owned();
            ensure!(
                count < 12
                    && (name == operation
                        || (!discovery && name != c.discovery && c.prerequisites.contains(&name))),
                "unexpected read"
            );
            let op = d.operations.get(&name).context("unknown read")?;
            let mut plan = Self::validate(resource, d, &name, op, step, Value::Null, source)?;
            if let Some(value) = plan.params.get(&c.resource) {
                ensure!(value == &resource[&c.resource], "changed resource")
            }
            if headers.is_empty() {
                let auth = if mode == "exchange" {
                    self.exchange(d, c, key, &exchange_body).await?
                } else {
                    ensure!(
                        key.strip_prefix("Bearer ").is_some_and(
                            |s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic())
                        ),
                        "invalid authorization"
                    );
                    Zeroizing::new(key.to_owned())
                };
                headers.push(("Authorization".to_owned(), auth));
                headers.extend(
                    c.headers
                        .iter()
                        .map(|(k, v)| (k.clone(), Zeroizing::new(v.clone()))),
                );
            }
            // The wire ceiling allows for fields removed before QuickJS.
            plan.max_bytes = op.max_bytes * 2;
            let (mut response, _) = self.read(&plan, &headers).await?;
            reduce(&mut response, &c.omit);
            ensure!(
                serde_json::to_vec(&response)?.len() <= op.max_bytes,
                "response too large"
            );
            input["results"]
                .as_array_mut()
                .context("missing results")?
                .push(response);
        }
        bail!("read budget exhausted")
    }
}
pub(crate) fn validate_config(id: &str, pem: &str) -> Result<()> {
    ensure!(pem.len() <= 8192, "invalid app key");
    signed(id, pem, 540).map(|_| ())
}

pub(crate) async fn prepare(
    provider: &dyn crate::Providers,
    plugin: &str,
    login: &str,
    id: &str,
    pem: &str,
) -> Result<Zeroizing<String>> {
    ensure!(
        valid_resource(plugin, login) && pem.len() <= 8192,
        "invalid installation"
    );
    let jwt = signed(id, pem, 540)?;
    let install = provider.discover_binding(plugin, &jwt, login).await?;
    Ok(Zeroizing::new(format!("app:{id}:{install}:{pem}")))
}

pub(crate) fn valid_resource(plugin: &str, id: &str) -> bool {
    Registry::bundled()
        .get(plugin)
        .ok()
        .and_then(|d| d.connection.as_ref())
        .is_some_and(|c| c.supports(&json!({&c.resource:id})))
}

impl Broker {
    pub(crate) async fn discover(&self, plugin: &str, jwt: &str, resource: &str) -> Result<u64> {
        let c = self
            .registry
            .get(plugin)?
            .connection
            .as_ref()
            .context("missing discovery")?;
        let result = self
            .connected_read(
                plugin,
                &c.discovery,
                json!({}),
                &json!({&c.resource:resource}),
                jwt,
            )
            .await?;
        Ok(decimal(result.data["id"].as_str().context("missing id")?)?.parse()?)
    }
    pub(crate) async fn test_connection(
        &self,
        plugin: &str,
        key: &str,
        resource: &str,
    ) -> Result<Summary> {
        let setup = crate::settings::setup::manifest::Registry::bundled()?;
        let op = setup
            .entry(plugin)
            .and_then(|e| e.test_operation())
            .context("missing connection test")?;
        let c = self
            .registry
            .get(plugin)?
            .connection
            .as_ref()
            .context("missing resource")?;
        self.connected_read(plugin, op, json!({}), &json!({&c.resource:resource}), key)
            .await
    }
}
