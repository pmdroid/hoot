//! Independently reviewed access approvals. `approved.json` lives in host
//! code, outside `plugins/`, so a plugin cannot widen its own access by editing
//! its declaration: anything the approval does not cover disables the plugin.
//! Installed plugins will store the same shape per version in PostgreSQL once
//! an admin reviews them (PAS-3898).
use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::manifest::{Access, Credential, Declaration, TextRead};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approvals {
    pub version: u32,
    pub plugins: BTreeMap<String, Approval>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Endpoints {
    pub authorization_url: String,
    pub token_url: String,
}

/// The ceiling for one plugin.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct Approval {
    pub scoped: Option<super::scoped::Scope>,
    /// HTTPS origins the plugin may call.
    pub origins: Vec<String>,
    #[serde(default, rename = "noteLinks")]
    pub note_links: BTreeMap<String, String>,
    pub link_origins: Vec<String>,
    /// Ordered fields in an encrypted legacy colon-separated connection.
    pub legacy_fields: Vec<String>,
    /// Pin reviewed HTTP methods and paths for sensitive read operations.
    pub routes: BTreeMap<String, String>,
    pub argument_paths: Vec<String>,
    pub mcp: BTreeMap<String, String>,
    pub mcp_tools: BTreeMap<String, String>,
    pub public_citations: Vec<String>,
    #[serde(default)]
    pub credential_prefix: BTreeMap<String, String>,
    /// Reviewed shared GraphQL documents by operation. Reviewers must check
    /// that each document reads the connection resource variable; the host
    /// validates that variable at runtime but does not parse the document.
    #[serde(default)]
    pub graphql: BTreeMap<String, String>,
    #[serde(default)]
    pub text: BTreeMap<String, TextRead>,
    #[serde(rename = "routeFields")]
    pub route_fields: Vec<String>,
    /// Every operation by name with its reviewed read/write class.
    pub operations: BTreeMap<String, Access>,
    /// The credential kind and its fixed destinations.
    pub credential: Option<Approved>,
    /// OAuth destinations for the reviewed `auth.ts` forms, by form ID.
    pub oauth: BTreeMap<String, Endpoints>,
    pub connection: Option<super::manifest::Connection>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Approved {
    HostAuthorization {
        pair_identity: Option<String>,
        resource: serde_json::Value,
    },
    /// Header names the credential may fill, compared case-insensitively.
    ApiKey { headers: Vec<String> },
    Oauth2 {
        authorization_url: String,
        token_url: String,
        #[serde(default)]
        public_client: bool,
        registration_review: Option<super::manifest::RegistrationReview>,
        #[serde(default)]
        allow_write_without_scope: bool,
        resource: Option<String>,
    },
    /// `exchange` is the full origin plus route template, or absent when the
    /// signed JWT itself is the credential.
    PrivateKey { exchange: Option<String> },
}

pub(crate) fn parse(raw: &str) -> Result<Approvals> {
    let approvals: Approvals = serde_json::from_str(raw).context("invalid access approvals")?;
    ensure!(
        approvals.version == super::manifest::VERSION,
        "unsupported approvals"
    );
    Ok(approvals)
}

impl Approvals {
    pub fn get(&self, plugin: &str) -> Option<&Approval> {
        self.plugins.get(plugin)
    }
}

/// Accept a structurally valid declaration only if the approval covers every
/// origin, operation, access class and credential destination.
pub(crate) fn admit(declaration: &Declaration, approval: Option<&Approval>) -> Result<()> {
    declaration.check()?;
    let approval = approval.context("plugin access is not approved")?;
    ensure!(
        declaration.connection == approval.connection
            && declaration
                .connection
                .as_ref()
                .is_none_or(|c| approval.oauth.contains_key(&c.oauth)),
        "unapproved shared read declaration"
    );
    ensure!(
        declaration.route_fields == approval.route_fields,
        "unapproved route fields"
    );
    ensure!(
        declaration.note_links == approval.note_links,
        "unapproved note links"
    );
    for origin in &declaration.origins {
        ensure!(approval.origins.contains(origin), "unapproved origin");
    }
    for (name, op) in &declaration.operations {
        ensure!(
            op.mcp.as_ref() == approval.mcp.get(name),
            "unapproved MCP version"
        );
        ensure!(
            op.public_citations == approval.public_citations.contains(name),
            "unapproved public citations"
        );
        ensure!(
            op.mcp_tool.as_ref() == approval.mcp_tools.get(name),
            "unapproved MCP tool"
        );
        ensure!(
            op.credential_prefix.as_ref() == approval.credential_prefix.get(name),
            "unapproved credential prefix"
        );
        ensure!(
            op.text.as_ref() == approval.text.get(name),
            "unapproved text read"
        );
        if declaration.connection.is_some() {
            ensure!(
                op.graphql.as_ref() == approval.graphql.get(name),
                "unapproved GraphQL document"
            );
        }
        ensure!(
            op.argument_path == approval.argument_paths.contains(name),
            "unapproved argument path"
        );
        if op.argument_path
            || !approval.routes.is_empty()
            || op.mcp.is_some()
            || !declaration.route_fields.is_empty()
        {
            ensure!(
                approval.routes.get(name) == Some(&format!("{} {}", op.method, op.route)),
                "unapproved operation route"
            );
        }
        for region in op.regions.values().filter(|r| !r.link.is_empty()) {
            let url = url::Url::parse(&region.link)?;
            ensure!(
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && approval
                        .link_origins
                        .contains(&url.origin().ascii_serialization()),
                "unapproved link"
            );
        }
        ensure!(
            approval.operations.get(name) == Some(&op.access),
            "unapproved operation or access class"
        );
    }
    let approved = approval
        .credential
        .as_ref()
        .context("unapproved credential")?;
    match (&declaration.credential, approved) {
        (
            Credential::HostAuthorization {
                resource,
                pair_identity,
                ..
            },
            Approved::HostAuthorization {
                resource: allowed,
                pair_identity: identity,
            },
        ) => ensure!(
            resource.is_object()
                && resource == allowed
                && pair_identity == identity
                && identity.as_ref().is_none_or(|name| declaration
                    .operations
                    .get(name)
                    .is_some_and(|op| op.access == Access::Read)),
            "unapproved resource"
        ),
        (Credential::ApiKey { headers, .. }, Approved::ApiKey { headers: allowed }) => {
            for h in headers {
                ensure!(
                    allowed.iter().any(|a| a.eq_ignore_ascii_case(&h.name)),
                    "unapproved credential header"
                );
            }
        }
        (
            Credential::Oauth2 {
                authorization_url,
                token_url,
                public_client,
                registration,
                allow_write_without_scope,
                resource,
                ..
            },
            Approved::Oauth2 {
                authorization_url: a,
                token_url: t,
                public_client: public,
                registration_review,
                allow_write_without_scope: same_scope,
                resource: approved_resource,
            },
        ) => ensure!(
            authorization_url == a
                && token_url == t
                && public_client == public
                && registration_review.as_ref().map_or_else(
                    || registration.is_none(),
                    |review| review.matches(&declaration.credential)
                )
                && allow_write_without_scope == same_scope
                && resource == approved_resource,
            "unapproved OAuth destination"
        ),
        (Credential::PrivateKey { exchange, .. }, Approved::PrivateKey { exchange: allowed }) => {
            let declared = exchange
                .as_ref()
                .map(|x| format!("{}{}", x.origin, x.route));
            ensure!(declared == *allowed, "unapproved token exchange");
        }
        _ => anyhow::bail!("unapproved credential kind"),
    }
    Ok(())
}
