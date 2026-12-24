//! Access manifest v1, built from `plugins/<id>/access.ts` by
//! `packages/sdk/access-build.ts`. The host revalidates every field here and
//! never trusts the SDK's own checks.
use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use url::Url;

pub(crate) const VERSION: u32 = 1;
pub(crate) const MAX_RESPONSE: usize = 1024 * 1024;
pub(crate) const MAX_BODY: usize = 64 * 1024;
pub(crate) const MAX_TIMEOUT_MS: u64 = 30_000;
const RESERVED: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "cookie",
    "proxy-authorization",
    "user-agent",
    "accept-encoding",
    "accept",
    "mcp-protocol-version",
    "mcp-method",
    "mcp-name",
    "mcp-session-id",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Access {
    Read,
    Write,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub version: u32,
    pub plugins: Vec<Declaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declaration {
    pub version: u32,
    pub plugin: String,
    pub origins: Vec<String>,
    pub destination: Option<Destination>,
    #[serde(default, rename = "noteLinks")]
    pub note_links: BTreeMap<String, String>,
    pub credential: Credential,
    pub operations: BTreeMap<String, Operation>,
    #[serde(default, rename = "routeFields")]
    pub route_fields: Vec<String>,
    pub connection: Option<Connection>,
    pub repository: Option<super::repository::Source>,
}

/// A single HTTPS origin supplied by an administrator before installation.
pub(crate) const DESTINATION_ORIGIN: &str = "https://plugin-destination.invalid";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Destination {
    pub label: String,
}

/// Merge one operation's exchange extras into the fixed body. Only new keys
/// are added, recursively through objects; an existing leaf may not change.
pub(crate) fn merge_exchange_body(
    base: &serde_json::Value,
    extra: &serde_json::Value,
) -> Result<serde_json::Value> {
    fn merge(
        target: &mut serde_json::Map<String, serde_json::Value>,
        extra: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        for (key, value) in extra {
            match target.get_mut(key) {
                None => {
                    target.insert(key.clone(), value.clone());
                }
                Some(serde_json::Value::Object(current)) => {
                    let Some(extra) = value.as_object() else {
                        anyhow::bail!("exchange extra changes exchange body");
                    };
                    merge(current, extra)?;
                }
                Some(_) => anyhow::bail!("exchange extra changes exchange body"),
            }
        }
        Ok(())
    }
    let mut merged = base.clone();
    let target = merged
        .as_object_mut()
        .context("exchange body must be an object")?;
    let extra = extra
        .as_object()
        .context("exchange extra must be an object")?;
    merge(target, extra)?;
    Ok(merged)
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Connection {
    pub resource: String,
    pub oauth: String,
    pub discovery: String,
    pub prerequisites: Vec<String>,
    pub headers: BTreeMap<String, String>,
    pub exchange_body: serde_json::Value,
    #[serde(default)]
    pub exchange_extra: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub exhausted_header: Option<String>,
    pub omit: Vec<String>,
    pub paths: BTreeMap<String, String>,
    pub citations: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    pub patterns: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Region {
    pub origin: String,
    pub link: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TextRead {
    pub redirect_hosts: Vec<String>,
    pub tail_bytes: usize,
}

impl TextRead {
    fn check(&self, access: Access, method: &str) -> Result<()> {
        ensure!(
            method == "GET" && access == Access::Read,
            "text requires a GET read operation"
        );
        ensure!(
            (1..=4).contains(&self.redirect_hosts.len()),
            "invalid redirect hosts"
        );
        ensure!(
            self.redirect_hosts
                .iter()
                .all(|host| valid_redirect_host(host)),
            "invalid redirect host"
        );
        ensure!((1..=65_536).contains(&self.tail_bytes), "invalid tail size");
        Ok(())
    }
}

pub(crate) fn valid_redirect_host(raw: &str) -> bool {
    let wildcard = raw.starts_with("*.");
    let host = if wildcard { &raw[2..] } else { raw };
    if host.is_empty()
        || host.len() > 253
        || host.contains('*')
        || host.parse::<std::net::IpAddr>().is_ok()
    {
        return false;
    }
    let labels: Vec<_> = host.split('.').collect();
    if wildcard && labels.len() < 2 {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    #[serde(default)]
    pub argument_path: bool,
    #[serde(default)]
    pub regions: BTreeMap<String, Region>,
    #[serde(default)]
    pub default_read: bool,
    #[serde(default)]
    pub clock: bool,
    #[serde(default)]
    pub text: Option<TextRead>,
    pub access: Access,
    pub method: String,
    pub mcp: Option<String>,
    pub mcp_tool: Option<String>,
    #[serde(default)]
    pub credential_prefix: Option<String>,
    pub origin: String,
    pub route: String,
    pub body: bool,
    pub graphql: Option<String>,
    #[serde(default)]
    pub steps: BTreeMap<String, Vec<usize>>,
    pub success_field: Option<String>,
    pub lookup: Option<Lookup>,
    pub query: Vec<String>,
    pub max_bytes: usize,
    pub timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lookup {
    pub tool: String,
    pub argument: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Field {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub max_bytes: usize,
    #[serde(default)]
    #[allow(dead_code)]
    pub accept: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Header {
    pub name: String,
    pub field: String,
    pub prefix: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exchange {
    pub origin: String,
    pub route: String,
    pub token_field: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RegistrationSource {
    Explicit,
    Metadata,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum PublicAuth {
    None,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registration {
    pub source: RegistrationSource,
    pub issuer: String,
    pub registration_endpoint: String,
    token_endpoint_auth_method: PublicAuth,
}

impl Registration {
    pub fn check(&self) -> Result<()> {
        origin(&self.issuer).or_else(|_| endpoint(&self.issuer).map(|_| ()))?;
        endpoint(&self.registration_endpoint)?;
        Ok(())
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistrationReview {
    pub registration: Registration,
    pub scopes: Vec<String>,
    pub write_scopes: Vec<String>,
}

impl RegistrationReview {
    pub fn matches(&self, credential: &Credential) -> bool {
        matches!(credential, Credential::Oauth2 {registration: Some(r), scopes, write_scopes, ..}
            if r == &self.registration && scopes == &self.scopes && write_scopes == &self.write_scopes)
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Credential {
    /// Reviewed origin for a host handshake, never a broker operation.
    OriginOnly { fields: Vec<Field> },
    HostAuthorization {
        pair_identity: Option<String>,
        resource: serde_json::Value,
        fields: Vec<Field>,
    },
    ApiKey {
        fields: Vec<Field>,
        headers: Vec<Header>,
    },
    Oauth2 {
        fields: Vec<Field>,
        authorization_url: String,
        token_url: String,
        scopes: Vec<String>,
        write_scopes: Vec<String>,
        #[serde(default)]
        public_client: bool,
        registration: Option<Registration>,
        #[serde(default)]
        allow_write_without_scope: bool,
        resource: Option<String>,
        pkce: bool,
        separator: String,
    },
    PrivateKey {
        fields: Vec<Field>,
        algorithm: String,
        lifetime_seconds: i64,
        exchange: Option<Exchange>,
    },
}

impl Credential {
    pub fn fields(&self) -> &[Field] {
        match self {
            Self::OriginOnly { fields }
            | Self::HostAuthorization { fields, .. }
            | Self::ApiKey { fields, .. }
            | Self::Oauth2 { fields, .. }
            | Self::PrivateKey { fields, .. } => fields,
        }
    }
}

fn name(s: &str) -> bool {
    let mut bytes = s.bytes();
    s.len() <= 48
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn operation_name(s: &str) -> bool {
    let mut bytes = s.bytes();
    s.len() <= 48
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A bare `https://host[:port]` origin.
pub(crate) fn origin(raw: &str) -> Result<()> {
    let url = Url::parse(raw).context("invalid origin")?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.origin().ascii_serialization() == raw,
        "origin must be https://host[:port]"
    );
    Ok(())
}

/// An absolute HTTPS endpoint without credentials, query or fragment.
pub(crate) fn endpoint(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).context("invalid endpoint")?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.as_str() == raw,
        "endpoint must be an absolute HTTPS URL"
    );
    Ok(url)
}

/// Placeholders of a route. Each must fill one whole path segment.
pub(crate) fn placeholders(route: &str) -> Result<Vec<&str>> {
    ensure!(
        route.starts_with('/')
            && route.len() <= 256
            && !route.contains("//")
            && route.bytes().all(|b| b.is_ascii_alphanumeric()
                || matches!(b, b'/' | b'_' | b'.' | b'~' | b'-' | b'{' | b'}')),
        "invalid route"
    );
    let mut names = Vec::new();
    for segment in route.split('/').skip(1) {
        ensure!(segment != "." && segment != "..", "invalid route");
        if segment.contains(['{', '}']) {
            let inner = segment
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .filter(|s| name(s))
                .context("placeholders must be whole segments")?;
            ensure!(!names.contains(&inner), "duplicate placeholder");
            names.push(inner);
        }
    }
    Ok(names)
}

/// Whether a fixed GraphQL document holds exactly one query or mutation.
pub(crate) fn graphql_access(document: &str) -> Result<Access> {
    ensure!(
        !document.trim().is_empty()
            && document.len() <= 8192
            && !document
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
        "invalid GraphQL document"
    );
    let words: Vec<&str> = document
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| matches!(*w, "query" | "mutation" | "subscription"))
        .collect();
    ensure!(
        words.len() == 1,
        "GraphQL document must hold one query or mutation"
    );
    let text = document.trim_start();
    match words[0] {
        "query" if text.starts_with("query") => Ok(Access::Read),
        "mutation" if text.starts_with("mutation") => Ok(Access::Write),
        _ => anyhow::bail!("GraphQL document must start with query or mutation"),
    }
}

fn header_value_safe(prefix: &str) -> bool {
    matches!(prefix, "" | "Bearer " | "Token " | "Basic ")
}

impl Field {
    fn check(&self) -> Result<()> {
        ensure!(
            name(&self.name)
                && !self.label.trim().is_empty()
                && self.label.len() <= 80
                && (1..=8192).contains(&self.max_bytes)
                && matches!(self.kind.as_str(), "text" | "secret" | "file"),
            "invalid credential field"
        );
        Ok(())
    }
}

impl Operation {
    fn check(&self, origins: &[String]) -> Result<()> {
        origin(&self.origin)?;
        ensure!(
            origins.contains(&self.origin),
            "operation origin is not declared"
        );
        placeholders(&self.route)?;
        ensure!(
            !(self.default_read || self.clock) || self.access == Access::Read,
            "invalid default read"
        );
        if !self.regions.is_empty() {
            ensure!(self.access == Access::Read, "regional reads must be reads");
            for (site, region) in &self.regions {
                ensure!(
                    !site.is_empty() && origins.contains(&region.origin),
                    "invalid regional origin"
                );
            }
        }
        ensure!(
            (1..=MAX_RESPONSE).contains(&self.max_bytes)
                && (100..=MAX_TIMEOUT_MS).contains(&self.timeout_ms),
            "invalid operation limits"
        );
        ensure!(
            self.query.iter().all(|q| name(q)),
            "invalid query parameter"
        );
        match self.method.as_str() {
            "GET" | "DELETE" => ensure!(!self.body, "body not allowed"),
            "POST" | "PUT" | "PATCH" => ensure!(self.body, "body expected"),
            _ => anyhow::bail!("unsupported method"),
        }
        // Only GET is implicitly a read. Any other method must say so, and a
        // DELETE, PUT or PATCH is always a write.
        match self.method.as_str() {
            "GET" => ensure!(self.access == Access::Read, "GET must be a read"),
            "POST" => {}
            _ => ensure!(self.access == Access::Write, "method must be a write"),
        }
        if let Some(name) = &self.mcp_tool {
            ensure!(
                self.mcp.is_some() && super::mcp::tool_name(name),
                "invalid MCP tool"
            );
        }
        if let Some(prefix) = &self.credential_prefix {
            ensure!(
                !prefix.is_empty() && header_value_safe(prefix),
                "invalid credential prefix"
            );
        }
        if let Some(version) = &self.mcp {
            ensure!(
                (version == super::mcp::SDK_VERSION || version == super::mcp::AUTO)
                    && self.method == "POST"
                    && self.graphql.is_none()
                    && (self.regions.is_empty() || version == super::mcp::AUTO),
                "invalid MCP operation"
            );
        }
        if let Some(document) = &self.graphql {
            ensure!(
                self.method == "POST" && self.query.is_empty(),
                "GraphQL operations POST variables only"
            );
            ensure!(
                graphql_access(document)? == self.access,
                "GraphQL access does not match its document"
            );
        }
        if let Some(text) = &self.text {
            text.check(self.access, &self.method)?;
        }
        Ok(())
    }
}

impl Declaration {
    /// Only the reviewed subset of public settings may become route parameters.
    pub fn route_params(
        &self,
        settings: &serde_json::Value,
    ) -> Result<serde_json::Map<String, serde_json::Value>> {
        let mut params = serde_json::Map::new();
        for key in &self.route_fields {
            let segment = settings
                .get(key)
                .and_then(|v| v.as_str())
                .context("missing route setting")?;
            ensure!(
                (1..=128).contains(&segment.len())
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
                "invalid route setting"
            );
            params.insert(key.clone(), segment.into());
        }
        Ok(params)
    }

    /// Structural validation independent of any approval.
    pub fn check(&self) -> Result<()> {
        if let Some(source) = &self.repository {
            source.validate(self)?;
        }
        ensure!(self.version == VERSION, "unsupported access manifest");
        ensure!(name(&self.plugin), "invalid plugin id");
        ensure!(!self.origins.is_empty(), "no origins");
        ensure!(self.note_links.len() <= 24, "too many note links");
        for (template, label) in &self.note_links {
            crate::notes::links::validate(template, label)?;
        }
        for (i, o) in self.origins.iter().enumerate() {
            origin(o)?;
            ensure!(!self.origins[..i].contains(o), "duplicate origin");
        }
        if let Some(destination) = &self.destination {
            let label = destination.label.as_bytes();
            ensure!(
                (1..=60).contains(&label.len())
                    && label[0].is_ascii_alphabetic()
                    && label
                        .iter()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-'))
                    && self.origins == [DESTINATION_ORIGIN]
                    && self.note_links.is_empty()
                    && self.connection.is_none()
                    && matches!(
                        self.credential,
                        Credential::ApiKey { .. } | Credential::OriginOnly { .. }
                    )
                    && self.operations.values().all(|op| {
                        op.origin == DESTINATION_ORIGIN
                            && op.mcp.is_none()
                            && op.graphql.is_none()
                            && op.text.is_none()
                            && op.regions.is_empty()
                    }),
                "unsupported configurable destination"
            );
        } else {
            ensure!(
                !self.origins.iter().any(|o| o == DESTINATION_ORIGIN),
                "destination field required"
            );
        }
        if matches!(self.credential, Credential::OriginOnly { .. }) {
            ensure!(
                self.origins.len() == 1
                    && self.operations.is_empty()
                    && self.credential.fields().is_empty()
                    && self.connection.is_none()
                    && self.route_fields.is_empty()
                    && self.note_links.is_empty(),
                "origin-only access cannot declare HTTP operations, credentials, or resources"
            );
            return Ok(());
        }
        ensure!(!self.operations.is_empty(), "no operations");
        ensure!(
            self.operations
                .values()
                .filter(|op| op.default_read)
                .count()
                <= 1,
            "ambiguous default read"
        );
        for (index, field) in self.route_fields.iter().enumerate() {
            ensure!(
                name(field) && !self.route_fields[..index].contains(field),
                "invalid route field"
            );
        }
        for (name, op) in &self.operations {
            ensure!(operation_name(name), "invalid operation name");
            op.check(&self.origins)?;
            if op.argument_path {
                ensure!(
                    self.route_fields.is_empty()
                        && self.connection.is_none()
                        && matches!(self.credential, Credential::ApiKey { .. })
                        && !placeholders(&op.route)?.is_empty()
                        && op.regions.is_empty()
                        && !op.clock
                        && op.text.is_none()
                        && op.mcp.is_none()
                        && op.graphql.is_none(),
                    "invalid argument path"
                );
            }
            if !self.route_fields.is_empty() {
                let params = placeholders(&op.route)?;
                ensure!(
                    self.connection.is_none()
                        && params.len() == self.route_fields.len()
                        && self
                            .route_fields
                            .iter()
                            .all(|key| params.contains(&key.as_str())),
                    "route field mismatch"
                );
            }
        }
        if let Some(c) = &self.connection {
            ensure!(
                name(&c.resource)
                    && c.patterns.contains_key(&c.resource)
                    && name(&c.oauth)
                    && c.exchange_body.is_object()
                    && matches!(
                        self.credential,
                        Credential::PrivateKey {
                            exchange: Some(_),
                            ..
                        }
                    )
                    && self.operations.values().all(|op| {
                        (op.method == "GET" && op.access == Access::Read)
                            || (op.method == "POST"
                                && op.access == Access::Read
                                && (op.graphql.is_some()
                                    || op.mcp.as_deref() == Some(super::mcp::AUTO)))
                    })
                    && c.prerequisites.iter().all(|k| {
                        self.operations
                            .get(k)
                            .is_some_and(|op| op.method == "GET" && op.access == Access::Read)
                    })
                    && self
                        .operations
                        .get(&c.discovery)
                        .is_some_and(|op| op.method == "GET" && op.access == Access::Read)
                    && c.prerequisites
                        .iter()
                        .chain(c.paths.keys())
                        .chain(c.citations.keys())
                        .chain([&c.discovery])
                        .all(|k| self.operations.contains_key(k))
                    && c.exchange_extra.iter().all(|(name, extra)| {
                        self.operations.contains_key(name)
                            && *name != c.discovery
                            && !c.prerequisites.contains(name)
                            && extra.is_object()
                            && merge_exchange_body(&c.exchange_body, extra).is_ok()
                    })
                    && c.exhausted_header.as_deref().is_none_or(|name| {
                        name.len() <= 128
                            && name.len() > 2
                            && name.to_ascii_lowercase().starts_with("x-")
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
                    && c.headers
                        .iter()
                        .all(|(k, v)| k.to_ascii_lowercase().starts_with("x-")
                            && reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_ok()
                            && reqwest::header::HeaderValue::from_str(v).is_ok()),
                "invalid shared read declaration"
            );
        }
        if self
            .operations
            .values()
            .any(|op| op.credential_prefix.is_some())
        {
            ensure!(
                matches!(self.credential, Credential::ApiKey { .. }),
                "credential prefix requires an API key"
            );
        }
        let fields = self.credential.fields();
        if matches!(self.credential, Credential::HostAuthorization { .. }) {
            ensure!(fields.is_empty(), "unexpected credential fields");
            for op in self.operations.values() {
                ensure!(
                    (op.graphql.is_some() || op.mcp.as_deref() == Some(super::mcp::AUTO))
                        && !op.steps.is_empty()
                        && op.lookup.as_ref().is_none_or(|l| op.access == Access::Read
                            && name(&l.argument)
                            && name(&l.tool))
                        && match op.access {
                            Access::Read => op.success_field.is_none(),
                            Access::Write if op.mcp.is_some() =>
                                op.success_field.is_none() && op.mcp_tool.is_some(),
                            Access::Write =>
                                op.success_field.as_deref().is_some_and(operation_name),
                        }
                        && op.steps.iter().all(|(name, positions)| operation_name(name)
                            && !positions.is_empty()
                            && positions
                                .iter()
                                .all(|n| *n < 5 && (*n == 0 || op.access == Access::Read))),
                    "invalid host credential workflow"
                );
            }
            return Ok(());
        }
        ensure!(!fields.is_empty(), "no credential fields");
        for (i, f) in fields.iter().enumerate() {
            f.check()?;
            ensure!(
                !fields[..i].iter().any(|g| g.name == f.name),
                "duplicate field"
            );
        }
        let text_field = |n: &str| fields.iter().any(|f| f.name == n && f.kind != "file");
        match &self.credential {
            Credential::OriginOnly { .. } | Credential::HostAuthorization { .. } => unreachable!(),
            Credential::ApiKey { headers, .. } => {
                ensure!((1..=4).contains(&headers.len()), "invalid headers");
                for (i, h) in headers.iter().enumerate() {
                    let lower = h.name.to_ascii_lowercase();
                    ensure!(
                        !h.name.is_empty()
                            && h.name.len() <= 64
                            && h.name
                                .bytes()
                                .next()
                                .is_some_and(|b| b.is_ascii_alphabetic())
                            && h.name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                            && !RESERVED.contains(&lower.as_str())
                            && header_value_safe(&h.prefix)
                            && text_field(&h.field)
                            && !headers[..i]
                                .iter()
                                .any(|g| g.name.eq_ignore_ascii_case(&h.name)),
                        "invalid credential header"
                    );
                }
            }
            Credential::Oauth2 {
                fields,
                authorization_url,
                token_url,
                scopes,
                write_scopes,
                separator,
                public_client,
                registration,
                allow_write_without_scope,
                pkce,
                resource,
            } => {
                endpoint(authorization_url)?;
                endpoint(token_url)?;
                if let Some(r) = registration {
                    ensure!(
                        *public_client && *pkce,
                        "registration requires a public PKCE client"
                    );
                    r.check()?;
                    for url in [&r.issuer, &r.registration_endpoint] {
                        ensure!(
                            self.origins
                                .contains(&Url::parse(url)?.origin().ascii_serialization()),
                            "unapproved registration origin"
                        );
                    }
                }
                let names: Vec<_> = fields.iter().map(|f| f.name.as_str()).collect();
                ensure!(
                    if *public_client {
                        *pkce && names == ["client_id"] && fields[0].kind == "text"
                    } else {
                        names == ["client_id", "client_secret"]
                            && fields[0].kind == "text"
                            && fields[1].kind == "secret"
                    },
                    "OAuth fields are host-defined"
                );
                ensure!(
                    *pkce || !self.operations.values().any(|op| op.mcp.is_some()),
                    "MCP OAuth requires PKCE"
                );
                if *allow_write_without_scope {
                    ensure!(
                        write_scopes.is_empty()
                            && self
                                .operations
                                .values()
                                .any(|op| op.access == Access::Write),
                        "invalid write consent"
                    );
                }
                if let Some(resource) = resource {
                    for op in self.operations.values() {
                        ensure!(
                            *resource == format!("{}{}", op.origin, op.route)
                                && op.query.is_empty()
                                && op.regions.is_empty()
                                && placeholders(&op.route)?.len() == self.route_fields.len(),
                            "OAuth resource must match the approved operation URL"
                        );
                    }
                }
                ensure!(matches!(separator.as_str(), " " | ","), "invalid separator");
                let all: Vec<_> = scopes.iter().chain(write_scopes).collect();
                for (i, s) in all.iter().enumerate() {
                    ensure!(
                        !s.is_empty()
                            && s.bytes()
                                .all(|b| b.is_ascii_graphic() && !matches!(b, b',' | b'"' | b'\\'))
                            && !all[..i].contains(s),
                        "invalid scope"
                    );
                }
            }
            Credential::PrivateKey {
                fields,
                algorithm,
                lifetime_seconds,
                exchange,
            } => {
                ensure!(algorithm == "RS256", "unsupported signature algorithm");
                ensure!(
                    (60..=600).contains(lifetime_seconds),
                    "invalid signature lifetime"
                );
                ensure!(
                    fields
                        .iter()
                        .any(|f| f.name == "issuer" && f.kind == "text")
                        && fields
                            .iter()
                            .any(|f| f.name == "private_key" && f.kind == "file"),
                    "private key credentials need issuer and private_key"
                );
                if let Some(x) = exchange {
                    origin(&x.origin)?;
                    ensure!(
                        self.origins.contains(&x.origin),
                        "exchange origin is not declared"
                    );
                    for p in placeholders(&x.route)? {
                        ensure!(
                            fields.iter().any(|f| f.name == p && f.kind == "text"),
                            "exchange placeholder must name a text field"
                        );
                    }
                    ensure!(name(&x.token_field), "invalid token field");
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn parse(raw: &str) -> Result<Manifest> {
    let manifest: Manifest = serde_json::from_str(raw).context("invalid access manifest")?;
    ensure!(manifest.version == VERSION, "unsupported access manifest");
    Ok(manifest)
}
