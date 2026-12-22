//! Provider-independent HTTP, credential and signing broker for plugins.
//!
//! A plugin declares its origins, operations and credential placement in
//! `plugins/<id>/access.ts` (access manifest v1). The host admits a
//! declaration only when the independently reviewed `broker/approved.json`
//! covers it. On every request the broker:
//!
//! - lets QuickJS name a declared operation and supply parameters, never a URL,
//!   header or credential;
//! - builds the URL from the declared origin and route, encoding parameters as
//!   whole path segments, and checks the final origin again;
//! - places API keys, OAuth access tokens or host-signed JWTs (optionally
//!   exchanged for installation tokens) into headers itself;
//! - enforces method, read/write class, response ceiling and deadline, and
//!   refuses redirects;
//! - retries only reads, and runs a write only with a host-issued confirmation
//!   bound to the exact request, recorded as a durable single-use receipt.
//!   An uncertain write is reported for reconciliation, never retried.
//!
//! No provider-specific code lives here. A new provider adds an access
//! declaration, a planner and an approval entry.

pub(crate) mod connection;
mod credential;
pub(crate) mod graphql;
pub(crate) mod manifest;
pub(crate) mod mcp;
pub(crate) mod oauth;
pub(crate) mod paws;
#[allow(dead_code, reason = "personal OAuth is not routed yet")]
pub(crate) mod personal_oauth;
pub(crate) mod policy;
pub(crate) mod principal;
pub(crate) mod scoped;
pub(crate) mod store;

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::Method;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use crate::providers::retry;
use manifest::{Access, Declaration, MAX_BODY, Manifest, Operation};
use policy::Approvals;
pub(crate) use principal::Principal;
use store::{Outcome, Receipt, Store};

/// The connection every plugin starts with. Named connections follow PAS-3875.
pub(crate) const SHARED: &str = "shared";
const MAX_TEXT: usize = 256;
const MAX_TOKEN_RESPONSE: usize = 64 * 1024;
const PAWS_ISSUES_ROUTE: &str = "/api/integrations/hoot/v1/issues";

fn paws_create(plugin: &str, operation: &str, op: &Operation) -> bool {
    plugin == "paws"
        && operation == "create"
        && op.access == Access::Write
        && op.method == "POST"
        && op.route == PAWS_ISSUES_ROUTE
        && op.mcp.is_none()
        && op.graphql.is_none()
}

static APPROVALS: LazyLock<Approvals> = LazyLock::new(|| {
    policy::parse(include_str!("broker/approved.json")).expect("invalid reviewed approvals")
});

/// The reviewed approvals compiled into this binary.
pub(crate) fn approvals() -> &'static Approvals {
    &APPROVALS
}

/// Admitted declarations. A declaration the approval does not fully cover is
/// left out, so the plugin has no network access at all.
pub(crate) struct Registry {
    declarations: BTreeMap<String, Arc<Declaration>>,
    rejected: Vec<(String, String)>,
}

impl Registry {
    pub fn new(manifest: Manifest, approvals: &Approvals) -> Self {
        let mut declarations = BTreeMap::new();
        let mut rejected = Vec::new();
        for d in manifest.plugins {
            match policy::admit(&d, approvals.get(&d.plugin)) {
                Ok(()) if !declarations.contains_key(&d.plugin) => {
                    declarations.insert(d.plugin.clone(), Arc::new(d));
                }
                Ok(()) => rejected.push((d.plugin, "duplicate declaration".into())),
                Err(e) => rejected.push((d.plugin, e.to_string())),
            }
        }
        Self {
            declarations,
            rejected,
        }
    }

    pub fn bundled() -> Arc<Self> {
        static BUNDLED: LazyLock<Arc<Registry>> = LazyLock::new(|| {
            let manifest = manifest::parse(include_str!(concat!(env!("OUT_DIR"), "/access.json")))
                .expect("invalid bundled access manifest");
            let registry = Registry::new(manifest, approvals());
            for (plugin, reason) in &registry.rejected {
                tracing::error!(
                    event = "plugin.access",
                    plugin,
                    outcome = "rejected",
                    reason,
                    "plugin access declaration rejected"
                );
            }
            Arc::new(registry)
        });
        BUNDLED.clone()
    }

    pub fn runtime(
        active: impl Fn(&str) -> bool,
        installed: &BTreeMap<String, Arc<crate::registry::Portable>>,
    ) -> Result<Arc<Self>> {
        let bundled = Self::bundled();
        let mut declarations = bundled.declarations.clone();
        declarations.retain(|id, _| active(id));
        for (id, release) in installed {
            let declaration = release
                .access
                .declarations
                .get(id)
                .context("missing approved declaration")?;
            ensure!(
                declarations
                    .insert(id.clone(), declaration.clone())
                    .is_none(),
                "duplicate plugin identity"
            );
        }
        Ok(Arc::new(Self {
            declarations,
            rejected: bundled.rejected.clone(),
        }))
    }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = &Declaration> {
        self.declarations.values().map(Arc::as_ref)
    }

    pub fn get(&self, plugin: &str) -> Result<&Declaration> {
        self.declarations
            .get(plugin)
            .map(Arc::as_ref)
            .context("plugin has no approved access")
    }

    pub fn citation(&self, url: &str) -> Option<String> {
        let parsed = Url::parse(url).ok()?;
        if parsed.as_str() != url
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || url.contains(['|', '<', '>', '&'])
        {
            return None;
        }
        let origin = parsed.origin().ascii_serialization();
        for declaration in self.declarations.values() {
            if let Some(c) = &declaration.connection {
                if let Some(label) = c.citation(url) {
                    return Some(format!("<{url}|{label}>"));
                }
                continue;
            }
            if scoped::scope(&declaration.plugin).is_some() {
                continue;
            }
            for op in declaration.operations.values() {
                if op.regions.values().any(|r| r.link == url) {
                    return Some(format!("<{url}|{}>", declaration.plugin));
                }
                if !op.regions.is_empty()
                    || op.origin != origin
                    || op.method != "GET"
                    || op.access != Access::Read
                {
                    continue;
                }
                let mut path = parsed.path().split('/');
                if op.route.split('/').all(|segment| {
                    path.next().is_some_and(|actual| {
                        if segment.starts_with('{') {
                            !actual.is_empty()
                        } else {
                            actual == segment
                        }
                    })
                }) && path.next().is_none()
                {
                    return Some(format!("<{url}|{}>", declaration.plugin));
                }
            }
        }
        None
    }

    pub fn rejected(&self) -> &[(String, String)] {
        &self.rejected
    }
}

/// A host-issued approval for exactly one write. Only the confirmation flow
/// creates it, after a person approved the request with this digest; plugin
/// output can never produce one.
pub(crate) struct Confirmation {
    receipt: String,
    digest: String,
}

impl Confirmation {
    pub(crate) fn approved(receipt: impl Into<String>, digest: impl Into<String>) -> Self {
        Self {
            receipt: receipt.into(),
            digest: digest.into(),
        }
    }
}

/// A validated request planned by a plugin, not yet sent.
pub(crate) struct Planned {
    plugin: String,
    operation: String,
    access: Access,
    method: Method,
    mcp: Option<String>,
    url: Url,
    body: Option<Value>,
    max_bytes: usize,
    timeout: Duration,
    text: Option<manifest::TextRead>,
    graphql: bool,
    digest: String,
    params: Value,
    input: Value,
    source: crate::plugins::Planner,
    link: Option<String>,
    paws_issue: bool,
}

impl Operation {
    pub fn supports(&self, resource: &Value) -> bool {
        let Some(params) = resource.as_object() else {
            return false;
        };
        if self.argument_path {
            return params.is_empty();
        }
        if !self.regions.is_empty() {
            return params.len() == 1
                && resource["site"]
                    .as_str()
                    .is_some_and(|s| self.regions.contains_key(s));
        }
        manifest::placeholders(&self.route).is_ok_and(|names| {
            names.len() == params.len()
                && names.iter().all(|name| {
                    params.get(*name).and_then(scalar).is_some_and(|value| {
                        value != "." && value != ".." && !value.contains(['/', '\\', '%'])
                    })
                })
        })
    }
}

impl Planned {
    pub(crate) fn paws_issue(&self) -> bool {
        self.paws_issue
    }
    /// Only exact route scopes are supported. A plugin cannot substitute a
    /// different path segment or silently omit a restricted dimension.
    pub fn covers(&self, resource: &Value) -> bool {
        &self.params == resource
    }

    pub fn source_link(&self) -> String {
        if let Some(link) = &self.link {
            return link.clone();
        }
        if self.method != Method::GET {
            return String::new();
        }
        let mut url = self.url.clone();
        url.set_query(None);
        url.into()
    }

    pub fn access(&self) -> Access {
        self.access
    }
    pub(crate) fn mcp_origin(&self) -> Option<url::Origin> {
        self.mcp.as_ref().map(|_| self.url.origin())
    }

    // Keep the confirmed digest bound to the original request. The only
    // additional fields come from the host's authenticated continuation.
    pub(crate) fn resume(&mut self, digest: &str, input: &mcp::Continuation) -> Result<()> {
        ensure!(
            self.mcp.is_some() && self.digest == digest,
            "MCP request changed"
        );
        let body = self.body.as_mut().context("missing MCP request")?;
        if let Some(state) = &input.state {
            body["params"]["requestState"] = json!(state);
        }
        body["params"]["inputResponses"] = Value::Object(
            input
                .ids
                .iter()
                .map(|id| (id.clone(), json!({"action":"accept"})))
                .collect(),
        );
        ensure!(
            serde_json::to_vec(body)?.len() <= MAX_BODY,
            "MCP continuation too large"
        );
        Ok(())
    }

    /// Binds a confirmation to this plugin, operation, URL and body.
    pub fn digest(&self) -> &str {
        &self.digest
    }
    /// What a person reviews before confirming a write. Contains no secret.
    pub fn preview(&self) -> Value {
        json!({"plugin": self.plugin, "operation": self.operation,
               "method": self.method.as_str(), "url": self.url.as_str(), "body": self.body})
    }
}

/// The write was not confirmed, or its outcome is unknown. Callers surface
/// this for reconciliation and never retry.
#[derive(Debug)]
pub(crate) struct Uncertain;
impl std::fmt::Display for Uncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("write outcome is uncertain and needs reconciliation")
    }
}
impl std::error::Error for Uncertain {}

#[async_trait::async_trait]
pub(crate) trait Guard: Send + Sync {
    async fn check(&self) -> Result<()>;
    async fn check_target(&self, _url: &Url) -> Result<()> {
        Ok(())
    }
}

pub(crate) struct Broker {
    resource: Value,
    legacy: Option<(String, store::Fields)>,
    guard: Option<Box<dyn Guard>>,
    registry: Arc<Registry>,
    store: Option<Arc<dyn Store>>,
    http: crate::egress::Client,
    paws_grant: Option<Zeroizing<String>>,
    paws_issue_id: Option<Arc<std::sync::Mutex<Option<uuid::Uuid>>>>,
    pub(crate) runtime: Option<crate::registry::Dispatch>,
    /// Tests send approved requests to a local mock after every check.
    #[cfg(test)]
    rewrite: Option<Url>,
}

#[async_trait::async_trait]
impl Guard for Broker {
    async fn check(&self) -> Result<()> {
        self.accept_step().await
    }
}

pub(crate) fn bundled_source(plugin: &str) -> Option<crate::plugins::Bundle> {
    let find = |list: &'static [(&'static str, &'static str)]| {
        list.iter()
            .find(|(id, _)| *id == plugin)
            .map(|&(id, source)| crate::plugins::Bundle { id, source })
    };
    let found = find(crate::plugins::BUNDLES);
    #[cfg(test)]
    let found = found.or_else(|| find(crate::plugins::FIXTURE_BUNDLES));
    found
}

pub(crate) fn connection_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

impl Broker {
    /// Callers must supply the approved revision and the egress client, which
    /// refuses redirects and destinations that are not public.
    pub fn new(
        registry: Arc<Registry>,
        store: Arc<dyn Store>,
        http: impl Into<crate::egress::Client>,
    ) -> Self {
        Self {
            store: Some(store),
            registry,
            ..Self::stateless(http)
        }
    }

    fn store(&self) -> Result<&dyn Store> {
        self.store.as_deref().context("missing credential store")
    }

    pub(crate) fn stateless(http: impl Into<crate::egress::Client>) -> Self {
        Self {
            resource: Value::Null,
            legacy: None,
            guard: None,
            registry: Registry::bundled(),
            store: None,
            http: http.into(),
            paws_grant: None,
            paws_issue_id: None,
            runtime: None,
            #[cfg(test)]
            rewrite: None,
        }
    }

    pub fn scoped(mut self, resource: &Value) -> Self {
        self.resource = resource.clone();
        self
    }
    pub fn paired(mut self, plugin: &str, key: &str) -> Result<Self> {
        let approval = approvals()
            .get(plugin)
            .context("unapproved legacy connection")?;
        let parts: Vec<_> = key.split(':').collect();
        ensure!(
            !approval.legacy_fields.is_empty() && parts.len() == approval.legacy_fields.len(),
            "invalid key count"
        );
        let fields = approval
            .legacy_fields
            .iter()
            .cloned()
            .zip(
                parts
                    .into_iter()
                    .map(|s| Zeroizing::new(s.as_bytes().to_vec())),
            )
            .collect();
        self.legacy = Some((plugin.to_owned(), fields));
        Ok(self)
    }

    pub fn guarded(mut self, guard: impl Guard + 'static) -> Self {
        self.guard = Some(Box::new(guard));
        self
    }

    async fn check(&self) -> Result<()> {
        if let Some(guard) = &self.guard {
            guard.check().await?;
        }
        Ok(())
    }

    async fn check_target(&self, url: &Url) -> Result<()> {
        if let Some(guard) = &self.guard {
            guard.check_target(url).await?;
        }
        Ok(())
    }

    async fn accept_step(&self) -> Result<()> {
        if let Some(runtime) = &self.runtime {
            runtime.check().await?;
        }
        self.check().await
    }

    async fn planner(&self, plugin: &str) -> Result<crate::plugins::Planner> {
        let source = if let Some(r) = &self.runtime {
            ensure!(r.id == plugin, "wrong planner");
            r.check().await?;
            r.plugin.planner.clone()
        } else {
            bundled_source(plugin)
                .context("plugin bundle unavailable")?
                .into()
        };
        Ok(source)
    }

    async fn route_params(&self, declaration: &Declaration, connection: &str) -> Result<Value> {
        if declaration.route_fields.is_empty() {
            return Ok(self.resource.clone());
        }
        let settings = self
            .store()?
            .settings(&declaration.plugin, connection)
            .await?;
        Ok(Value::Object(declaration.route_params(&settings)?))
    }

    /// Run the plugin's planner and validate the single call it asks for.
    pub async fn plan(&self, plugin: &str, operation: &str, args: Value) -> Result<Planned> {
        self.plan_for(plugin, operation, args, &self.resource).await
    }

    async fn plan_for(
        &self,
        plugin: &str,
        operation: &str,
        args: Value,
        resource: &Value,
    ) -> Result<Planned> {
        let declaration = self.registry.get(plugin)?;
        ensure!(
            declaration.connection.is_none(),
            "shared connection required"
        );
        let op = declaration
            .operations
            .get(operation)
            .context("undeclared operation")?;
        ensure!(args.is_object(), "invalid arguments");
        let source = self.planner(plugin).await?;
        let mut args = args;
        if !op.regions.is_empty() {
            ensure!(op.supports(resource), "unsupported site");
        }
        if op.clock {
            args["now"] = json!(chrono::Utc::now().timestamp());
        }
        let input = json!({"operation": operation, "args": args, "results": []});
        let step = source.run(input.clone()).await?;
        self.accept_step().await?;
        let planned = Self::validate(resource, declaration, operation, op, step, input, source)?;
        self.check_target(&planned.url).await?;
        Ok(planned)
    }

    fn validate(
        resource: &Value,
        declaration: &Declaration,
        operation: &str,
        op: &Operation,
        mut step: Value,
        input: Value,
        source: impl Into<crate::plugins::Planner>,
    ) -> Result<Planned> {
        let call = step
            .as_object_mut()
            .filter(|o| o.len() == 1)
            .and_then(|o| o.get_mut("call"))
            .and_then(Value::as_object_mut)
            .context("unexpected plugin step")?;
        ensure!(
            call.len() == 4 && call.get("operation").and_then(Value::as_str) == Some(operation),
            "mismatched call"
        );
        let mut params = take_object(call, "params")?;
        if op.argument_path {
            ensure!(
                params.is_empty() && op.supports(resource),
                "argument paths cannot override grants"
            );
            for key in manifest::placeholders(&op.route)? {
                let id = input["args"][key].as_str().context("missing path ID")?;
                ensure!(
                    (1..=128).contains(&id.len())
                        && id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
                    "invalid path ID"
                );
                params.insert(key.into(), id.into());
            }
        }
        if !declaration.route_fields.is_empty() {
            ensure!(
                params.is_empty() && op.supports(resource),
                "route parameters are host-owned"
            );
            params = declaration.route_params(resource)?;
        }
        let query = take_object(call, "query")?;
        let body = match call.remove("body") {
            Some(Value::Null) => None,
            Some(Value::Object(o)) => Some(o),
            _ => bail!("invalid call body"),
        };
        let region = if op.regions.is_empty() {
            None
        } else {
            Some(
                op.regions
                    .get(resource["site"].as_str().context("missing site")?)
                    .context("unsupported site")?,
            )
        };
        let origin = region.map_or(&op.origin, |r| &r.origin);
        let path = declaration
            .connection
            .as_ref()
            .and_then(|c| c.paths.get(operation));
        let url = build_url(
            op,
            origin,
            &params,
            &query,
            scoped::scope(&declaration.plugin).is_some(),
            path,
        )?;
        ensure!(
            url.origin().ascii_serialization() == *origin && declaration.origins.contains(origin),
            "unapproved destination"
        );
        let mut body = match (&op.graphql, body) {
            (Some(document), variables) => {
                let variables = variables.unwrap_or_default();
                if let Some(connection) = &declaration.connection {
                    let actual = variables.get(&connection.resource).and_then(scalar);
                    let expected = resource.get(&connection.resource).and_then(scalar);
                    ensure!(actual.is_some() && actual == expected, "changed resource");
                    for (name, value) in &variables {
                        let text = scalar(value).context("invalid variable")?;
                        ensure!(connection.matches(name, &text), "invalid variable");
                    }
                }
                Some(json!({"query": document, "variables": variables}))
            }
            (None, Some(body)) => {
                ensure!(op.body, "operation takes no body");
                Some(Value::Object(body))
            }
            (None, None) => None,
        };
        if op.mcp.is_some() {
            let request = body.as_mut().context("MCP requires a JSON body")?;
            ensure!(
                mcp::permitted(request, op.access, op.mcp_tool.as_deref()),
                "unapproved MCP request"
            );
            ensure!(
                request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"]
                    == mcp::SDK_VERSION,
                "MCP version mismatch"
            );
            // Override planner-supplied capabilities, including older SDK bundles.
            request["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] =
                json!({"elicitation":{"url":{}}});
            ensure!(
                request["params"].get("inputResponses").is_none()
                    && request["params"].get("requestState").is_none(),
                "unapproved MCP continuation"
            );
        } else if let Some(request) = &body {
            ensure!(
                request["method"] != "tools/call" && request["method"] != "tools/list",
                "MCP requests require an MCP operation"
            );
        }
        if paws_create(&declaration.plugin, operation, op) {
            ensure!(
                body.as_ref()
                    .and_then(Value::as_object)
                    .is_some_and(|body| {
                        body.len() == 2
                            && body.get("title").is_some_and(Value::is_string)
                            && body.get("description").is_some_and(Value::is_string)
                    }),
                "unexpected issue brief fields"
            );
        }
        if let Some(body) = &body {
            ensure!(
                serde_json::to_vec(body)?.len() <= MAX_BODY,
                "request body too large"
            );
        }
        let method = Method::from_bytes(op.method.as_bytes())?;
        let mut identity = json!([
            "hoot/plugin-call/v1",
            declaration.plugin,
            operation,
            op.method,
            url.as_str(),
            body
        ]);
        if let Some(version) = &op.mcp {
            identity = json!(["hoot/mcp-call/v1", version, identity]);
        }
        let digest = hex(&Sha256::digest(serde_json::to_vec(&identity)?));
        Ok(Planned {
            plugin: declaration.plugin.clone(),
            operation: operation.into(),
            access: op.access,
            method,
            mcp: op.mcp.clone(),
            url,
            body,
            max_bytes: op.max_bytes,
            timeout: Duration::from_millis(op.timeout_ms),
            text: op.text.clone(),
            graphql: op.graphql.is_some(),
            digest,
            link: region.map(|r| r.link.clone()),
            params: if region.is_some() || op.argument_path {
                resource.clone()
            } else {
                Value::Object(params)
            },
            input,
            source: source.into(),
            paws_issue: paws_create(&declaration.plugin, operation, op),
        })
    }

    /// Send a planned request with the credential of `principal` and let the
    /// plugin project the response. The principal is resolved by the host
    /// from the verified channel, so a plan can never pick another one.
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "broker tests drive the engine through this entry point"
        )
    )]
    pub async fn execute(
        &self,
        planned: Planned,
        principal: &Principal,
        confirmation: Option<&Confirmation>,
    ) -> Result<Value> {
        self.execute_observed(planned, principal, confirmation, None)
            .await
    }

    pub(crate) async fn execute_observed(
        &self,
        mut planned: Planned,
        principal: &Principal,
        confirmation: Option<&Confirmation>,
        observe: Option<(&mcp::reads::Reads, &mcp::reads::Policy)>,
    ) -> Result<Value> {
        ensure!(
            principal.plugin() == planned.plugin && principal.access() == planned.access,
            "principal does not cover this request"
        );
        let connection = principal.connection();
        ensure!(connection_id(connection), "invalid connection");
        let declaration = self.registry.get(&planned.plugin)?;
        // A dynamic operation still requires the dispatcher grant. Only
        // reclassify transport after checking the final wire request.
        let observed_read = planned.access == Access::Write
            && confirmation.is_none()
            && observe
                .is_some_and(|(reads, policy)| reads.permits_plan(policy, &planned, connection));
        if planned.access == Access::Write && !observed_read {
            let c = confirmation.context("write requires confirmation")?;
            ensure!(
                c.digest == planned.digest && !c.receipt.is_empty() && c.receipt.len() <= 128,
                "confirmation does not match this write"
            );
        }
        let op = declaration
            .operations
            .get(&planned.operation)
            .context("undeclared operation")?;
        loop {
            self.check().await?;
            self.check_target(&planned.url).await?;
            let mut headers = credential::headers_for(
                self,
                declaration,
                connection,
                planned.access,
                &planned.url,
                &planned.operation,
            )
            .await?;
            if planned.paws_issue {
                ensure!(confirmation.is_some(), "Paws issue requires confirmation");
                headers.push((
                    "X-Paws-User-Grant".into(),
                    self.paws_grant
                        .as_ref()
                        .context("Paws member is not linked")?
                        .clone(),
                ));
            }
            let mut response = match if observed_read {
                Access::Read
            } else {
                planned.access
            } {
                Access::Read => {
                    let watch = observe.map(|(reads, policy)| mcp::CatalogObservation {
                        reads,
                        policy,
                        connection,
                    });
                    self.read_with_catalog(&planned, &headers, watch)
                        .await
                        .map_err(|e| {
                            if planned.input["results"]
                                .as_array()
                                .is_some_and(|pages| !pages.is_empty())
                                && e.is::<mcp::Login>()
                            {
                                anyhow!("MCP input on a later page is unsupported")
                            } else {
                                e
                            }
                        })?
                        .0
                }
                Access::Write => {
                    let receipt = &confirmation.expect("checked above").receipt;
                    self.write(&mut planned, connection, receipt, &headers)
                        .await?
                }
            };
            self.check().await?;
            if let Some((reads, policy)) = observe
                && planned.mcp.is_some()
                && let Some(body) = planned.body.as_ref()
                && body["method"] != "tools/list"
            {
                reads.observe(
                    policy,
                    &planned.plugin,
                    planned.url.as_str(),
                    connection,
                    body,
                    &response,
                );
            }
            if planned.paws_issue
                && let Some(fields) = response.as_object_mut()
                && let Some(id) = fields.remove("issue_id")
                && let Some(result) = &self.paws_issue_id
                && let Ok(mut result) = result.lock()
            {
                *result = id
                    .as_str()
                    .and_then(|s| uuid::Uuid::parse_str(s).ok())
                    .filter(|id| !id.is_nil());
            }
            let mut input = planned.input;
            let pages = input["results"].as_array_mut().context("missing results")?;
            pages.push(response);
            let count = pages.len();
            let step = planned.source.run(input.clone()).await?;
            self.accept_step().await?;
            if step.get("call").is_none() {
                return finished(step);
            }
            ensure!(
                planned.access == Access::Read && count < 5,
                "unexpected continuation"
            );
            let next = Self::validate(
                &self.resource,
                declaration,
                &planned.operation,
                op,
                step,
                input,
                planned.source,
            )?;
            ensure!(planned.params == next.params, "page changed resource");
            planned = next;
        }
    }

    pub(crate) async fn setup_read(
        &self,
        plugin: &str,
        connection: &str,
        op: &str,
        args: Value,
        fields: Option<&store::Fields>,
    ) -> Result<Value> {
        let resource = self
            .route_params(self.registry.get(plugin)?, connection)
            .await?;
        let plan = self.plan_for(plugin, op, args, &resource).await?;
        ensure!(plan.access == Access::Read, "setup requires read");
        let d = self.registry.get(plugin)?;
        let headers = match fields {
            Some(fields) => credential::setup_headers(self, d, fields).await?,
            None => {
                credential::headers_for(self, d, connection, Access::Read, &plan.url, op).await?
            }
        };
        let (response, _) = self.read(&plan, &headers).await?;
        let mut input = plan.input;
        input["results"] = json!([response]);
        let step = plan.source.run(input).await?;
        self.accept_step().await?;
        finished(step)
    }

    pub async fn validate_keys(&self, plugin: &str, operation: &str) -> Result<()> {
        ensure!(self.legacy.is_some(), "missing candidate keys");
        let result = self
            .setup_read(plugin, SHARED, operation, json!({}), None)
            .await?;
        ensure!(result["valid"] == true, "invalid credentials");
        Ok(())
    }

    /// Convenience for reads: plan and execute.
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "broker tests drive reads through this entry point"
        )
    )]
    pub async fn read_operation(
        &self,
        principal: &Principal,
        operation: &str,
        args: Value,
    ) -> Result<Value> {
        let planned = self.plan(principal.plugin(), operation, args).await?;
        ensure!(
            planned.access == Access::Read,
            "write requires confirmation"
        );
        self.execute(planned, principal, None).await
    }

    async fn read(
        &self,
        planned: &Planned,
        headers: &[(String, Zeroizing<String>)],
    ) -> Result<(Value, String)> {
        self.read_with_catalog(planned, headers, None).await
    }

    async fn read_with_catalog(
        &self,
        planned: &Planned,
        headers: &[(String, Zeroizing<String>)],
        watch: Option<mcp::CatalogObservation<'_>>,
    ) -> Result<(Value, String)> {
        let mut attempt = 1;
        loop {
            self.check().await?;
            match self.send(planned, headers, watch).await {
                Ok(value) => return Ok(value),
                Err(Failure::Temporary { delay, reason: _ })
                    if retry::wait(
                        "plugin",
                        attempt,
                        delay,
                        crate::diag::classify(&delay.into()).0.label(),
                    )
                    .await =>
                {
                    attempt += 1
                }
                Err(f) => return Err(f.into()),
            }
        }
    }

    async fn write(
        &self,
        planned: &mut Planned,
        connection: &str,
        receipt: &str,
        headers: &[(String, Zeroizing<String>)],
    ) -> Result<Value> {
        self.check_target(&planned.url).await?;
        self.store()?
            .begin_write(&Receipt {
                id: receipt,
                plugin: &planned.plugin,
                connection,
                operation: &planned.operation,
                digest: &planned.digest,
            })
            .await?;
        self.check().await?;
        let op = self
            .registry
            .get(&planned.plugin)?
            .operations
            .get(&planned.operation)
            .context("undeclared operation")?;
        if paws_create(&planned.plugin, &planned.operation, op) {
            // This metadata does not change the approved issue brief or its
            // digest. The same single-use receipt always produces one key.
            let request_id = state_digest(&format!("hoot/paws-create/v1:{receipt}"));
            planned.body.as_mut().context("missing issue brief")?["request_id"] =
                Value::String(request_id);
        }
        let result = self.send(planned, headers, None).await.map(|p| p.0);
        let outcome = match &result {
            Ok(_) => Outcome::Succeeded,
            Err(Failure::Rejected(_)) => Outcome::Failed,
            Err(_) => Outcome::Uncertain,
        };
        self.store()?.finish_write(receipt, outcome).await?;
        tracing::info!(
            event = "plugin.write",
            plugin = planned.plugin,
            operation = planned.operation,
            outcome = outcome.as_str(),
            "plugin write"
        );
        match result {
            Ok(value) => Ok(value),
            Err(Failure::Rejected(e)) => Err(e),
            Err(_) => Err(Uncertain.into()),
        }
    }

    /// The address a request is sent to. Every outbound call passes here, so
    /// a destination that is a non-public address or a local name stops
    /// before a request is built.
    fn wire(&self, url: &Url) -> Result<Url> {
        crate::egress::admit(url)?;
        #[cfg(test)]
        if let Some(base) = &self.rewrite {
            let mut wired = base.clone();
            wired.set_path(url.path());
            wired.set_query(url.query());
            return Ok(wired);
        }
        Ok(url.clone())
    }

    async fn send(
        &self,
        planned: &Planned,
        headers: &[(String, Zeroizing<String>)],
        watch: Option<mcp::CatalogObservation<'_>>,
    ) -> Result<(Value, String), Failure> {
        self.check_target(&planned.url)
            .await
            .map_err(Failure::Rejected)?;
        let mut req = self
            .http
            .request(
                planned.method.clone(),
                self.wire(&planned.url).map_err(Failure::Rejected)?,
            )
            .header("Accept", "application/json");
        for (name, value) in headers {
            let mut value = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| Failure::Rejected(anyhow!("invalid credential")))?;
            value.set_sensitive(true);
            req = req.header(name.as_str(), value);
        }
        if planned.mcp.is_some() {
            return mcp::hosted_catalog(
                self.registry
                    .get(&planned.plugin)
                    .map_err(Failure::Rejected)?,
                Some(self),
                req,
                planned,
                watch,
            )
            .await;
        }
        if let Some(body) = &planned.body {
            req = req.json(body);
        }
        if let Some(r) = &self.runtime {
            r.check().await.map_err(Failure::Rejected)?;
        }
        let exhausted = self
            .registry
            .get(&planned.plugin)
            .ok()
            .and_then(|d| d.connection.as_ref())
            .and_then(|c| c.exhausted_header.as_deref());
        if let Some(text) = &planned.text {
            return self
                .receive_text(req, text, planned.timeout, exhausted)
                .await;
        }
        let (value, links) = receive_page(
            req,
            planned.max_bytes,
            planned.timeout,
            if planned.paws_issue {
                ResponseKind::PawsIssue
            } else {
                ResponseKind::Json
            },
            exhausted,
        )
        .await?;
        if planned.graphql && value.get("errors").is_some_and(|errors| !errors.is_null()) {
            return Err(Failure::Rejected(anyhow!("GraphQL request rejected")));
        }
        Ok((value, links))
    }

    async fn receive_text(
        &self,
        first: reqwest::RequestBuilder,
        text: &manifest::TextRead,
        deadline: Duration,
        exhausted: Option<&str>,
    ) -> Result<(Value, String), Failure> {
        tokio::time::timeout(deadline, async {
            let mut response = first
                .send()
                .await
                .map_err(|error| send_failure(error, true))?;
            let status = response.status();
            if matches!(status.as_u16(), 302 | 303 | 307) {
                let target = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|location| redirect_target(location, text))
                    .ok_or_else(|| Failure::Unknown(anyhow!("unauthorized redirect")))?;
                self.check_target(&target)
                    .await
                    .map_err(Failure::Rejected)?;
                if let Some(runtime) = &self.runtime {
                    runtime.check().await.map_err(Failure::Rejected)?;
                }
                let second = self
                    .http
                    .get(self.wire(&target).map_err(Failure::Rejected)?)
                    .header(
                        reqwest::header::RANGE,
                        format!("bytes=-{}", text.tail_bytes),
                    );
                let mut response = second
                    .send()
                    .await
                    .map_err(|error| send_failure(error, false))?;
                let status = response.status();
                if status.is_redirection() {
                    return Err(Failure::Unknown(anyhow!("unauthorized redirect")));
                }
                if !status.is_success() {
                    return Err(status_failure(&response, exhausted, false));
                }
                return text_body(&mut response, status, text.tail_bytes).await;
            }
            if status.is_redirection() {
                return Err(Failure::Unknown(anyhow!("unauthorized redirect")));
            }
            if !status.is_success() {
                return Err(status_failure(&response, exhausted, true));
            }
            text_body(&mut response, status, text.tail_bytes).await
        })
        .await
        .map_err(|_| Failure::Unknown(anyhow!("provider timeout")))?
    }

    /// Admin discovery uses a session-bound candidate or a resolved workspace
    /// grant. It never creates a channel principal or authorizes writes.
    pub(crate) async fn bundled_setup_read(
        &self,
        plugin: &str,
        operation: &str,
        call: Value,
        fields: &store::Fields,
    ) -> Result<(Value, String)> {
        let d = self.registry.get(plugin)?;
        let op = d
            .operations
            .get(operation)
            .context("unknown setup operation")?;
        ensure!(
            operation.starts_with("setup_") && op.access == Access::Read,
            "not a setup read"
        );
        let plan = Self::validate(
            &self.resource,
            d,
            operation,
            op,
            json!({"call":call}),
            Value::Null,
            bundled_source(plugin).context("missing plugin")?,
        )?;
        let manifest::Credential::ApiKey { headers, .. } = &d.credential else {
            bail!("unsupported placement")
        };
        let mut req = self
            .http
            .request(plan.method.clone(), self.wire(&plan.url)?)
            .header("Accept", "application/json")
            .header("User-Agent", "Hoot");
        for h in headers {
            let prefix = &h.prefix;
            let raw = Zeroizing::new(format!("{prefix}{}", credential::text(fields, &h.field)?));
            let mut value = reqwest::header::HeaderValue::from_str(&raw)?;
            value.set_sensitive(true);
            req = req.header(&h.name, value);
        }
        if plan.mcp.is_some() {
            return mcp::hosted(d, Some(self), req, &plan)
                .await
                .map_err(Into::into);
        }
        if let Some(body) = plan.body {
            req = req.json(&body);
        }
        let exhausted = d
            .connection
            .as_ref()
            .and_then(|c| c.exhausted_header.as_deref());
        receive_page(
            req,
            plan.max_bytes,
            plan.timeout,
            ResponseKind::Json,
            exhausted,
        )
        .await
        .map_err(Into::into)
    }

    /// POST a token request. Never retried: refresh tokens rotate.
    pub(crate) async fn token(
        &self,
        url: &str,
        form: &[(&str, &str)],
        auth: Option<&str>,
    ) -> Result<Value> {
        let url = Url::parse(url)?;
        let mut req = self
            .http
            .post(self.wire(&url)?)
            .header("Accept", "application/json");
        if let Some(auth) = auth {
            let mut value = reqwest::header::HeaderValue::from_str(auth)?;
            value.set_sensitive(true);
            req = req.header("Authorization", value);
        }
        req = if form.is_empty() {
            req.json(&json!({}))
        } else {
            req.form(form)
        };
        if let Some(r) = &self.runtime {
            r.check().await?;
        }
        let kind = if form.contains(&("grant_type", "refresh_token")) {
            ResponseKind::OAuthRefresh
        } else {
            ResponseKind::Json
        };
        receive_page(req, MAX_TOKEN_RESPONSE, Duration::from_secs(15), kind, None)
            .await
            .map(|(data, _)| data)
            .map_err(|err| match err {
                Failure::Rejected(inner)
                    if inner.is::<crate::settings::RefreshRejected>()
                        || inner.is::<crate::egress::Refused>() =>
                {
                    inner
                }
                _ => ReadFailure::Denied.into(),
            })
    }

    #[cfg(test)]
    pub(crate) fn with_rewrite(mut self, base: &str) -> Self {
        self.rewrite = Some(Url::parse(base).unwrap());
        self
    }
}

/// Safe classification for a failed plugin read. Never carries provider text,
/// header values or a status number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadFailure {
    Denied,
    NotFound,
    RateLimited,
    ProviderFailed,
}

impl ReadFailure {
    fn from_status(code: u16, retry_after: bool, exhausted: bool) -> Self {
        match code {
            401 => Self::Denied,
            403 if retry_after || exhausted => Self::RateLimited,
            403 => Self::Denied,
            404 | 410 => Self::NotFound,
            429 => Self::RateLimited,
            _ => Self::ProviderFailed,
        }
    }
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::NotFound => "not_found",
            Self::RateLimited => "rate_limited",
            Self::ProviderFailed => "provider_failed",
        }
    }
    pub(crate) fn scope(self) -> &'static str {
        match self {
            Self::Denied => "The connection lacks permission for this read.",
            Self::NotFound => {
                "The provider reported not found, which can also mean the connection has no access."
            }
            Self::RateLimited => "The provider is limiting requests, try again later.",
            Self::ProviderFailed => {
                "Only this operation failed. Keep verified findings and explain any material gap inline."
            }
        }
    }
}

impl std::fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for ReadFailure {}

enum Failure {
    /// Retryable for reads. For writes the outcome is unknown.
    Temporary {
        delay: retry::Temporary,
        reason: Option<ReadFailure>,
    },
    /// The service definitely refused the request.
    Rejected(anyhow::Error),
    /// The request may or may not have reached the service.
    Unknown(anyhow::Error),
}

impl From<Failure> for anyhow::Error {
    fn from(f: Failure) -> Self {
        match f {
            Failure::Temporary { delay, reason } => match reason {
                Some(reason) => reason.into(),
                None => delay.into(),
            },
            Failure::Rejected(e) | Failure::Unknown(e) => e,
        }
    }
}

// Never surface reqwest errors or bodies: they may contain URLs, headers or
// vendor text.
async fn receive(
    req: reqwest::RequestBuilder,
    limit: usize,
    deadline: Duration,
) -> Result<Value, Failure> {
    receive_page(req, limit, deadline, ResponseKind::Json, None)
        .await
        .map(|(body, _)| body)
}

enum ResponseKind {
    Json,
    OAuthRefresh,
    Registration,
    PawsIssue,
}

/// A failed credential request reads as denied, unless Hoot itself refused
/// the destination, which only the operator can fix.
fn denied(failure: Failure) -> anyhow::Error {
    match failure {
        Failure::Rejected(e) if e.is::<crate::egress::Refused>() => e,
        _ => ReadFailure::Denied.into(),
    }
}

fn send_failure(error: reqwest::Error, retryable: bool) -> Failure {
    if crate::egress::refused(&error) {
        // Nothing was sent, so this is neither retried nor left uncertain.
        Failure::Rejected(crate::egress::Refused.into())
    } else if error.is_builder() {
        Failure::Rejected(anyhow!("invalid request"))
    } else if retryable && error.is_connect() {
        Failure::Temporary {
            delay: retry::Temporary(Duration::ZERO),
            reason: None,
        }
    } else {
        Failure::Unknown(anyhow!("provider request failed"))
    }
}

fn status_failure(
    response: &reqwest::Response,
    exhausted: Option<&str>,
    retryable: bool,
) -> Failure {
    let status = response.status();
    let code = status.as_u16();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .is_some();
    let exhausted_zero = exhausted
        .and_then(|name| reqwest::header::HeaderName::from_bytes(name.as_bytes()).ok())
        .and_then(|name| response.headers().get(name))
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim() == "0");
    if retryable && retry::status(code.into()) {
        return Failure::Temporary {
            delay: retry::Temporary(retry::after(response)),
            reason: Some(ReadFailure::from_status(code, false, false)),
        };
    }
    Failure::Rejected(ReadFailure::from_status(code, retry_after, exhausted_zero).into())
}

fn redirect_target(location: &str, text: &manifest::TextRead) -> Option<Url> {
    let url = Url::parse(location).ok()?;
    let url::Host::Domain(host) = url.host()? else {
        return None;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|port| port != 443)
        || !text
            .redirect_hosts
            .iter()
            .any(|allowed| redirect_host_matches(allowed, host))
    {
        return None;
    }
    Some(url)
}

fn redirect_host_matches(allowed: &str, host: &str) -> bool {
    if let Some(suffix) = allowed.strip_prefix("*.") {
        host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
    } else {
        host == allowed
    }
}

fn keep_tail(ring: &mut VecDeque<u8>, chunk: &[u8], cap: usize) {
    if chunk.len() >= cap {
        ring.clear();
        ring.extend(&chunk[chunk.len() - cap..]);
        return;
    }
    let overflow = (ring.len() + chunk.len()).saturating_sub(cap);
    for _ in 0..overflow {
        ring.pop_front();
    }
    ring.extend(chunk);
}

async fn text_body(
    response: &mut reqwest::Response,
    status: reqwest::StatusCode,
    tail_bytes: usize,
) -> Result<(Value, String), Failure> {
    const LIMIT: usize = 16 * 1024 * 1024;
    let partial = status == reqwest::StatusCode::PARTIAL_CONTENT;
    let mut ring = VecDeque::with_capacity(tail_bytes);
    let mut total = 0usize;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure::Unknown(anyhow!("provider response interrupted")))?
    {
        total = total
            .checked_add(chunk.len())
            .filter(|bytes| *bytes <= LIMIT)
            .ok_or_else(|| Failure::Unknown(anyhow!("provider body too large")))?;
        keep_tail(&mut ring, &chunk, tail_bytes);
    }
    let bytes: Vec<u8> = ring.into_iter().collect();
    let decoded = String::from_utf8_lossy(&bytes);
    let text: String = decoded
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect();
    Ok((
        json!({"text": text, "truncated": partial || total > tail_bytes, "bytes": total}),
        String::new(),
    ))
}

async fn response_body(response: &mut reqwest::Response, limit: usize) -> Result<Value, Failure> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure::Unknown(anyhow!("provider response interrupted")))?
    {
        if chunk.len() > limit - body.len() {
            return Err(Failure::Unknown(anyhow!("provider body too large")));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map_err(|_| Failure::Unknown(anyhow!("invalid provider response")))
}

async fn receive_page(
    req: reqwest::RequestBuilder,
    limit: usize,
    deadline: Duration,
    kind: ResponseKind,
    exhausted: Option<&str>,
) -> Result<(Value, String), Failure> {
    tokio::time::timeout(deadline, async {
        let mut response = req.send().await.map_err(|e| send_failure(e, true))?;
        let status = response.status();
        if status.is_redirection() {
            return Err(Failure::Unknown(anyhow!("unauthorized redirect")));
        }
        if !status.is_success() {
            let code = status.as_u16();
            if code == 401 && matches!(kind, ResponseKind::PawsIssue) {
                return Err(Failure::Rejected(paws::UserGrantRejected.into()));
            }
            if matches!(code, 400 | 401)
                && matches!(kind, ResponseKind::OAuthRefresh)
                && response_body(&mut response, limit)
                    .await
                    .is_ok_and(|body| crate::oauth_flow::refresh_rejected(&body))
            {
                return Err(Failure::Rejected(crate::settings::RefreshRejected.into()));
            }
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .is_some();
            let exhausted_zero = exhausted
                .and_then(|name| reqwest::header::HeaderName::from_bytes(name.as_bytes()).ok())
                .and_then(|name| response.headers().get(name))
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.trim() == "0");
            let temporary = retry::status(code.into());
            if temporary {
                return Err(Failure::Temporary {
                    delay: retry::Temporary(retry::after(&response)),
                    reason: Some(ReadFailure::from_status(code, false, false)),
                });
            }
            return Err(Failure::Rejected(
                ReadFailure::from_status(code, retry_after, exhausted_zero).into(),
            ));
        }
        if matches!(kind, ResponseKind::Registration)
            && (status != reqwest::StatusCode::CREATED
                || !response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| {
                        v.split(';')
                            .next()
                            .unwrap_or_default()
                            .trim()
                            .eq_ignore_ascii_case("application/json")
                    }))
        {
            return Err(Failure::Unknown(anyhow!("invalid registration response")));
        }
        let links = response
            .headers()
            .get_all("link")
            .iter()
            .map(|v| v.to_str())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Failure::Unknown(anyhow!("invalid pagination")))?
            .join(",");
        let value = response_body(&mut response, limit).await?;
        Ok((value, links))
    })
    .await
    .map_err(|_| Failure::Unknown(anyhow!("provider timeout")))?
}

fn take_object(call: &mut Map<String, Value>, key: &str) -> Result<Map<String, Value>> {
    match call.remove(key) {
        Some(Value::Object(o)) => Ok(o),
        _ => bail!("invalid call {key}"),
    }
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) if n.is_i64() => Some(n.to_string()),
        Value::String(s)
            if !s.is_empty() && s.len() <= MAX_TEXT && !s.chars().any(char::is_control) =>
        {
            Some(s.clone())
        }
        _ => None,
    }
}

/// Fill route placeholders with whole, percent-encoded segments.
pub(crate) fn fill(base: &str, route: &str, value: impl Fn(&str) -> Option<String>) -> Result<Url> {
    fill_path(base, route, None, value)
}
fn fill_path(
    base: &str,
    route: &str,
    path: Option<&str>,
    value: impl Fn(&str) -> Option<String>,
) -> Result<Url> {
    manifest::placeholders(route)?;
    let mut url = Url::parse(base)?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| anyhow!("invalid origin"))?;
        segments.clear();
        for segment in route.split('/').skip(1) {
            match segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                Some(name) => {
                    let v = value(name).context("missing route parameter")?;
                    ensure!(v != "." && v != "..", "invalid route parameter");
                    if Some(name) == path {
                        ensure!(
                            v.len() <= 400 && !v.contains('\\') && !v.chars().any(char::is_control),
                            "invalid path"
                        );
                        for part in v.split('/') {
                            ensure!(!matches!(part, "" | "." | ".."), "invalid path");
                            segments.push(part);
                        }
                    } else {
                        segments.push(&v);
                    }
                }
                None => {
                    segments.push(segment);
                }
            }
        }
    }
    Ok(url)
}

fn build_url(
    op: &Operation,
    origin: &str,
    params: &Map<String, Value>,
    query: &Map<String, Value>,
    scoped: bool,
    path: Option<&String>,
) -> Result<Url> {
    let names = manifest::placeholders(&op.route)?;
    ensure!(
        params.len() == names.len() && params.keys().all(|k| names.contains(&k.as_str())),
        "route parameters do not match the declaration"
    );
    let mut url = fill_path(origin, &op.route, path.map(String::as_str), |name| {
        if path.is_some_and(|p| p == name) {
            return params.get(name)?.as_str().map(str::to_owned);
        }
        params.get(name).and_then(scalar)
    })?;
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in query {
            ensure!(op.query.contains(name), "undeclared query parameter");
            if !scoped {
                if value == "" {
                    pairs.append_pair(name, "");
                } else {
                    pairs.append_pair(name, &scalar(value).context("invalid query value")?);
                }
                continue;
            }
            let values = value
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(value));
            ensure!((1..=16).contains(&values.len()), "invalid query length");
            for v in values {
                if let Some(text) = v.as_str() {
                    ensure!(
                        text.len() <= 512 && !text.chars().any(char::is_control),
                        "invalid query value"
                    );
                    pairs.append_pair(name, text);
                } else {
                    pairs.append_pair(name, &scalar(v).context("invalid query value")?);
                }
            }
        }
    }
    Ok(url)
}

// Exactly {"done": {"data": {..}, "link": ""}}.
fn finished(mut step: Value) -> Result<Value> {
    let done = step
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("done"))
        .and_then(Value::as_object)
        .context("unexpected plugin step")?;
    ensure!(
        done.len() == 2 && done.get("link") == Some(&json!("")) && done["data"].is_object(),
        "invalid plugin result"
    );
    Ok(step["done"]["data"].take())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn state_digest(state: &str) -> String {
    hex(&Sha256::digest(state.as_bytes()))
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod sentry_tests;
