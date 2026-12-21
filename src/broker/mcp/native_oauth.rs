//! Host-only OAuth contract for native remote MCP connections.
//! This module does not fetch metadata, register clients, persist token grants,
//! or publish a callback route. See docs/native-mcp-oauth.md for those gates.
#![allow(
    dead_code,
    reason = "native OAuth host route integration is a separate slice"
)]

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_METADATA: usize = 32 * 1024;
const PENDING_TTL: i64 = 600;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Application {
    // These are reviewed public client pins, not secrets or provider defaults.
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub client_id: String,
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata_url: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    pub team: String,
    pub generation: i64,
    pub actor: String,
    pub dashboard_session: String,
    pub connection: Uuid,
    pub connection_revision: i64,
    pub application: Uuid,
    pub application_revision: i64,
}

#[derive(Deserialize)]
pub(crate) struct ResourceMetadata {
    pub resource: String,
    pub authorization_servers: Vec<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct AuthorizationMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default)]
    pub registration_endpoint: Option<String>,
    response_types_supported: Vec<String>,
    token_endpoint_auth_methods_supported: Vec<String>,
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pending {
    pub scope: Scope,
    pub state_digest: String,
    expires: i64,
    verifier: Zeroizing<String>,
    redirect: String,
    resource: String,
    issuer: String,
    token_endpoint: String,
    client_id: String,
    require_issuer: bool,
}

pub(crate) struct Verified {
    resource: Url,
    authorization: Url,
    token: Url,
    issuer: Url,
    client_id: String,
    scopes: Vec<String>,
    require_issuer: bool,
}

// Deliberately smaller than the general MCP transport. OAuth resource identity
// is exact canonically serialized HTTPS, including its path and trailing slash.
// Public DNS answers and network policy must additionally be checked by the
// HTTP host at request time. Parsing a URL does not make it a safe destination.
pub(crate) fn url(raw: &str) -> Result<Url> {
    ensure!(
        raw.len() <= 2048
            && !raw
                .bytes()
                .any(|c| c.is_ascii_whitespace() || c.is_ascii_control()),
        "invalid native OAuth URL"
    );
    let url = Url::parse(raw).context("invalid native OAuth URL")?;
    let domain = url.domain().unwrap_or_default();
    ensure!(
        url.scheme() == "https"
            && url.as_str() == raw
            && !domain.is_empty()
            && domain.contains('.')
            && !domain.ends_with('.')
            && ![".localhost", ".local", ".internal", ".home.arpa"]
                .iter()
                .any(|suffix| domain.ends_with(suffix))
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "native OAuth requires an exact HTTPS URL with no credentials, query or fragment"
    );
    Ok(url)
}

fn metadata_url(base: &Url, name: &str) -> Url {
    let suffix = if base.path() == "/" { "" } else { base.path() };
    let mut url = base.clone();
    url.set_path(&format!("/.well-known/{name}{suffix}"));
    url
}

pub(crate) fn resource_metadata_targets(
    resource: &Url,
    advertised: Option<&str>,
) -> Result<Vec<Url>> {
    if let Some(advertised) = advertised {
        let candidate = url(advertised)?;
        ensure!(
            candidate.origin() == resource.origin(),
            "OAuth resource metadata must share the MCP origin"
        );
        return Ok(vec![candidate]);
    }
    let exact = metadata_url(resource, "oauth-protected-resource");
    let mut root = resource.clone();
    root.set_path("/");
    let root = metadata_url(&root, "oauth-protected-resource");
    if exact == root {
        Ok(vec![exact])
    } else {
        Ok(vec![exact, root])
    }
}

pub(crate) fn issuer_metadata_targets(issuer: &Url) -> Vec<Url> {
    let mut candidates = vec![
        metadata_url(issuer, "oauth-authorization-server"),
        metadata_url(issuer, "openid-configuration"),
    ];
    if issuer.path() != "/" {
        let mut oidc = issuer.clone();
        oidc.set_path(&format!(
            "{}/.well-known/openid-configuration",
            issuer.path().trim_end_matches('/')
        ));
        if !candidates.contains(&oidc) {
            candidates.push(oidc);
        }
    }
    candidates
}

pub(crate) fn advertised_resource_metadata(
    headers: &mcp_http::header::HeaderMap,
) -> Result<Option<String>> {
    let mut selected = None;
    for field in headers.get_all(mcp_http::header::WWW_AUTHENTICATE) {
        let raw = field.to_str().context("invalid OAuth challenge")?;
        ensure!(raw.len() <= 4096, "OAuth challenge exceeds its budget");
        let Some((scheme, params)) = raw.split_once(' ') else {
            continue;
        };
        if !scheme.eq_ignore_ascii_case("bearer") {
            continue;
        }
        let mut quoted = false;
        let mut start = 0;
        let split = params
            .char_indices()
            .filter_map(|(i, c)| {
                if c == '"' {
                    quoted = !quoted;
                }
                (c == ',' && !quoted).then_some(i)
            })
            .chain(std::iter::once(params.len()));
        for end in split {
            let item = params[start..end].trim();
            start = end + 1;
            let Some((name, raw)) = item.split_once('=') else {
                continue;
            };
            if !name.trim().eq_ignore_ascii_case("resource_metadata") {
                continue;
            }
            let value = raw
                .trim()
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .context("invalid OAuth resource metadata challenge")?;
            ensure!(
                !value.contains(['"', '\\']) && selected.is_none(),
                "ambiguous OAuth resource metadata challenge"
            );
            selected = Some(url(value)?.to_string());
        }
        ensure!(!quoted, "malformed OAuth challenge");
    }
    Ok(selected)
}

pub(crate) fn valid_scope(scope: &str) -> bool {
    (1..=128).contains(&scope.len())
        && scope
            .bytes()
            .all(|b| matches!(b, 0x21 | 0x23..=0x5B | 0x5D..=0x7E))
}

impl Application {
    #[cfg(test)]
    pub(crate) fn metadata_targets(&self, resource: &str) -> Result<(Url, Url)> {
        let resource = url(resource)?;
        let issuer = url(&self.issuer)?;
        Ok((
            resource_metadata_targets(&resource, self.resource_metadata_url.as_deref())?.remove(0),
            issuer_metadata_targets(&issuer).remove(0),
        ))
    }

    /// Only pass bytes obtained from a no-redirect, public DNS-pinned GET to the
    /// respective reviewed metadata URLs, without attaching any credentials.
    pub(crate) fn verify(
        &self,
        resource: &str,
        resource_document: (&Url, &[u8]),
        issuer_document: (&Url, &[u8]),
    ) -> Result<Verified> {
        let resource_candidates =
            resource_metadata_targets(&url(resource)?, self.resource_metadata_url.as_deref())?;
        let issuer_candidates = issuer_metadata_targets(&url(&self.issuer)?);
        ensure!(
            resource_candidates.contains(resource_document.0)
                && issuer_candidates.contains(issuer_document.0),
            "native OAuth metadata URL changed"
        );
        ensure!(
            resource_document.1.len() <= MAX_METADATA && issuer_document.1.len() <= MAX_METADATA,
            "native OAuth metadata exceeds its budget"
        );
        let resource_metadata: ResourceMetadata =
            serde_json::from_slice(resource_document.1).context("invalid MCP resource metadata")?;
        let issuer_metadata: AuthorizationMetadata =
            serde_json::from_slice(issuer_document.1).context("invalid OAuth issuer metadata")?;
        ensure!(
            resource_metadata.resource == resource
                && resource_metadata.authorization_servers.len() <= 16
                && resource_metadata
                    .authorization_servers
                    .contains(&self.issuer)
                && issuer_metadata.issuer == self.issuer
                && issuer_metadata.authorization_endpoint == self.authorization_endpoint
                && issuer_metadata.token_endpoint == self.token_endpoint,
            "native OAuth resource, issuer or endpoint differs from the reviewed pin"
        );
        ensure!(
            issuer_metadata
                .response_types_supported
                .iter()
                .any(|v| v == "code")
                && issuer_metadata
                    .token_endpoint_auth_methods_supported
                    .iter()
                    .any(|v| v == "none")
                && issuer_metadata
                    .code_challenge_methods_supported
                    .iter()
                    .any(|v| v == "S256"),
            "issuer must advertise a public authorization-code client with PKCE S256"
        );
        ensure!(
            (1..=256).contains(&self.client_id.len())
                && self.client_id.bytes().all(|b| b.is_ascii_graphic())
                && self.scopes.len() <= 16
                && self.scopes.iter().all(|scope| valid_scope(scope))
                && self
                    .scopes
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == self.scopes.len(),
            "invalid OAuth public client ID or reviewed scopes"
        );
        Ok(Verified {
            resource: url(resource)?,
            authorization: url(&self.authorization_endpoint)?,
            token: url(&self.token_endpoint)?,
            issuer: url(&self.issuer)?,
            client_id: self.client_id.clone(),
            scopes: self.scopes.clone(),
            require_issuer: issuer_metadata.authorization_response_iss_parameter_supported,
        })
    }
}

impl Verified {
    /// Return a browser redirect and a host-only pending record. Persist pending
    /// encrypted and atomically with the connection/app revision before exposing
    /// the authorize URL. Do not log the URL or serialize pending to the browser.
    pub(crate) fn start(
        &self,
        scope: Scope,
        public_hoot: &str,
        now: i64,
    ) -> Result<(Url, Pending)> {
        let mut redirect = url(public_hoot)?;
        ensure!(redirect.path() == "/", "expected Hoot's public origin");
        redirect.set_path(&format!("/auth/mcp/{}/callback", scope.application));
        let state = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let verifier = Zeroizing::new(URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state_digest = digest_state(&state)?;
        let mut consent = self.authorization.clone();
        consent
            .query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect.as_str())
            .append_pair("response_type", "code")
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", self.resource.as_str());
        if !self.scopes.is_empty() {
            consent
                .query_pairs_mut()
                .append_pair("scope", &self.scopes.join(" "));
        }
        let pending = Pending {
            scope,
            state_digest,
            expires: now
                .checked_add(PENDING_TTL)
                .context("invalid authorization time")?,
            verifier,
            redirect: redirect.into(),
            resource: self.resource.to_string(),
            issuer: self.issuer.to_string(),
            token_endpoint: self.token.to_string(),
            client_id: self.client_id.clone(),
            require_issuer: self.require_issuer,
        };
        Ok((consent, pending))
    }
}

pub(crate) fn digest_state(state: &str) -> Result<String> {
    ensure!(
        state.len() == 43
            && state
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "invalid OAuth state"
    );
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(state.as_bytes())))
}

pub(crate) struct Exchange {
    pub endpoint: Url,
    // Only the token endpoint receives this body. Do not log it or forward it
    // on redirects. The resource server subsequently gets only its own token.
    pub form: Zeroizing<String>,
}

impl Pending {
    /// Caller MUST first consume the pending row atomically using state digest,
    /// exact workspace generation, session, connection and application revision,
    /// and expiry. The consuming Rust receiver is not a persistence replay lock.
    pub(crate) fn redeem(
        self,
        scope: &Scope,
        current: &Verified,
        state: &str,
        code: &str,
        issuer: Option<&str>,
        now: i64,
    ) -> Result<Exchange> {
        ensure!(
            &self.scope == scope
                && now < self.expires
                && self.state_digest == digest_state(state)?
                && self.resource == current.resource.as_str()
                && self.issuer == current.issuer.as_str()
                && self.token_endpoint == current.token.as_str()
                && self.client_id == current.client_id
                && self.require_issuer == current.require_issuer,
            "stale or mismatched native OAuth callback"
        );
        ensure!(
            (!self.require_issuer || issuer.is_some())
                && issuer.is_none_or(|iss| iss == self.issuer)
                && (1..=4096).contains(&code.len())
                && code.bytes().all(|b| b.is_ascii_graphic()),
            "invalid native OAuth issuer or authorization code"
        );
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", code)
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", &self.redirect)
            .append_pair("code_verifier", &self.verifier)
            .append_pair("resource", &self.resource)
            .finish();
        Ok(Exchange {
            endpoint: current.token.clone(),
            form: Zeroizing::new(form),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const RESOURCE: &str = "https://mcp.example.test/account/mcp";
    const ISSUER: &str = "https://oauth.example.test/tenant";
    const AUTHORIZATION: &str = "https://oauth.example.test/tenant/authorize";
    const TOKEN: &str = "https://token.example.test/tenant/token";

    #[test]
    fn native_oauth_discovery_prefers_standard_metadata_and_pins_the_challenge()
    -> anyhow::Result<()> {
        use mcp_http::header::{HeaderMap, HeaderValue, WWW_AUTHENTICATE};
        let resource = url("https://mcp.example.test/team/tools")?;
        let candidates = resource_metadata_targets(&resource, None)?;
        assert_eq!(
            candidates.iter().map(Url::as_str).collect::<Vec<_>>(),
            [
                "https://mcp.example.test/.well-known/oauth-protected-resource/team/tools",
                "https://mcp.example.test/.well-known/oauth-protected-resource",
            ]
        );
        let issuer = url("https://auth.example.test/tenant")?;
        assert_eq!(
            issuer_metadata_targets(&issuer)
                .iter()
                .map(Url::as_str)
                .collect::<Vec<_>>(),
            [
                "https://auth.example.test/.well-known/oauth-authorization-server/tenant",
                "https://auth.example.test/.well-known/openid-configuration/tenant",
                "https://auth.example.test/tenant/.well-known/openid-configuration",
            ]
        );
        let mut headers = HeaderMap::new();
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static(
            "Bearer realm=\"with, a comma\", resource_metadata=\"https://mcp.example.test/reviewed\", scope=\"read\""
        ));
        let advertised = advertised_resource_metadata(&headers)?;
        let exact = resource_metadata_targets(&resource, advertised.as_deref())?;
        assert_eq!(exact[0].as_str(), "https://mcp.example.test/reviewed");
        assert!(
            resource_metadata_targets(&resource, Some("https://other.example.test/mcp")).is_err()
        );
        headers.append(
            WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer resource_metadata=\"https://mcp.example.test/other\""),
        );
        assert!(advertised_resource_metadata(&headers).is_err());
        Ok(())
    }

    fn app() -> Application {
        Application {
            issuer: ISSUER.into(),
            authorization_endpoint: AUTHORIZATION.into(),
            token_endpoint: TOKEN.into(),
            client_id: "native-fixture".into(),
            scopes: vec!["tools:read".into(), "openid".into()],
            resource_metadata_url: None,
        }
    }

    fn documents() -> (Value, Value) {
        (
            json!({"resource":RESOURCE,"authorization_servers":[ISSUER]}),
            json!({"issuer":ISSUER,"authorization_endpoint":AUTHORIZATION,"token_endpoint":TOKEN,
                "response_types_supported":["code"],"token_endpoint_auth_methods_supported":["none"],
                "code_challenge_methods_supported":["S256"],"authorization_response_iss_parameter_supported":true}),
        )
    }

    fn verify(r: Value, i: Value) -> Result<Verified> {
        let app = app();
        let (r_url, i_url) = app.metadata_targets(RESOURCE)?;
        app.verify(
            RESOURCE,
            (&r_url, &serde_json::to_vec(&r)?),
            (&i_url, &serde_json::to_vec(&i)?),
        )
    }

    fn scope() -> Scope {
        Scope {
            team: "W".into(),
            generation: 2,
            actor: "U".into(),
            dashboard_session: Uuid::new_v4().to_string(),
            connection: Uuid::new_v4(),
            connection_revision: 3,
            application: Uuid::new_v4(),
            application_revision: 4,
        }
    }

    #[test]
    fn metadata_paths_pin_exact_resource_and_advertised_public_issuer() {
        let app = app();
        let (r_url, i_url) = app.metadata_targets(RESOURCE).unwrap();
        assert_eq!(
            r_url.as_str(),
            "https://mcp.example.test/.well-known/oauth-protected-resource/account/mcp"
        );
        assert_eq!(
            i_url.as_str(),
            "https://oauth.example.test/.well-known/oauth-authorization-server/tenant"
        );
        let (resource, issuer) = documents();
        assert!(verify(resource.clone(), issuer.clone()).is_ok());
        let mut wrong_resource = resource.clone();
        wrong_resource["resource"] = json!(format!("{RESOURCE}/"));
        assert!(verify(wrong_resource, issuer.clone()).is_err());
        let mut wrong_issuer = resource.clone();
        wrong_issuer["authorization_servers"] = json!(["https://other.example.test/"]);
        assert!(verify(wrong_issuer, issuer.clone()).is_err());
        for (field, value) in [
            ("issuer", json!("https://other.example.test/")),
            (
                "authorization_endpoint",
                json!("https://other.example.test/authorize"),
            ),
            ("token_endpoint", json!("https://other.example.test/token")),
            ("response_types_supported", json!(["token"])),
            (
                "token_endpoint_auth_methods_supported",
                json!(["client_secret_post"]),
            ),
            ("code_challenge_methods_supported", json!(["plain"])),
        ] {
            let mut altered = issuer.clone();
            altered[field] = value;
            assert!(verify(resource.clone(), altered).is_err(), "{field}");
        }
        let other = Url::parse("https://other.example.test/document").unwrap();
        assert!(
            app.verify(
                RESOURCE,
                (&other, &serde_json::to_vec(&resource).unwrap()),
                (&i_url, &serde_json::to_vec(&issuer).unwrap())
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_urls_that_cannot_be_safely_pinned() {
        let app = app();
        for raw in [
            "http://mcp.example.test/mcp",
            "https://user:pass@mcp.example.test/mcp",
            "https://mcp.example.test/mcp#something",
            "https://mcp.example.test/mcp?api_key=secret",
            "https://mcp.example.test:8443/mcp",
            "https://mcp.example.test./mcp",
            "https://127.0.0.1/mcp",
            "https://[::1]/mcp",
            "https://service.localhost/mcp",
            "https://service.internal/mcp",
            "https://MCP.example.test/mcp",
        ] {
            assert!(app.metadata_targets(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn consent_and_exchange_share_the_exact_resource_redirect_and_s256() {
        let (r, i) = documents();
        let verified = verify(r, i).unwrap();
        let fixture = scope();
        let (consent, pending) = verified
            .start(fixture.clone(), "https://hoot.example.test/", 20)
            .unwrap();
        let query: std::collections::BTreeMap<_, _> = consent.query_pairs().into_owned().collect();
        assert_eq!(consent.path(), "/tenant/authorize");
        assert_eq!(query["client_id"], "native-fixture");
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["resource"], RESOURCE);
        assert_eq!(query["scope"], "tools:read openid");
        let redirect_uri = format!(
            "https://hoot.example.test/auth/mcp/{}/callback",
            fixture.application
        );
        assert_eq!(query["redirect_uri"], redirect_uri);

        // Exercise the serialized host-only pending form as a future vault payload.
        let sealed_payload = Zeroizing::new(serde_json::to_string(&pending).unwrap());
        let pending: Pending = serde_json::from_str(&sealed_payload).unwrap();
        assert_eq!(pending.state_digest, digest_state(&query["state"]).unwrap());
        let exchange = pending
            .redeem(
                &fixture,
                &verified,
                &query["state"],
                "example-code",
                Some(ISSUER),
                25,
            )
            .unwrap();
        let form: std::collections::BTreeMap<_, _> =
            url::form_urlencoded::parse(exchange.form.as_bytes())
                .into_owned()
                .collect();
        assert_eq!(exchange.endpoint.as_str(), TOKEN);
        assert_eq!(
            query["code_challenge"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()))
        );
        assert_eq!(form["resource"], RESOURCE);
        assert_eq!(form["redirect_uri"], redirect_uri);
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["code"], "example-code");
        assert!(!form.contains_key("client_secret"));
        assert!(!form.contains_key("state"));
    }

    #[test]
    fn consent_and_exchange_keep_their_exact_wire_order() {
        let (r, i) = documents();
        let verified = verify(r, i).unwrap();
        let fixture = scope();
        let (consent, pending) = verified
            .start(fixture.clone(), "https://hoot.example.test/", 20)
            .unwrap();
        let names: Vec<_> = consent
            .query_pairs()
            .map(|(name, _)| name.into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "client_id",
                "redirect_uri",
                "response_type",
                "state",
                "code_challenge",
                "code_challenge_method",
                "resource",
                "scope"
            ]
        );
        let query: std::collections::BTreeMap<_, _> = consent.query_pairs().into_owned().collect();
        assert_eq!(query["response_type"], "code");
        // State and verifier are 32 random bytes each, never reused for one another.
        let state = &query["state"];
        assert_eq!(state.len(), 43);
        let exchange = pending
            .redeem(&fixture, &verified, state, "example-code", Some(ISSUER), 25)
            .unwrap();
        let form: Vec<_> = url::form_urlencoded::parse(exchange.form.as_bytes())
            .into_owned()
            .collect();
        let verifier = form[4].1.clone();
        assert_eq!(verifier.len(), 43);
        assert_ne!(&verifier, state);
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            form,
            [
                pair("grant_type", "authorization_code"),
                pair("code", "example-code"),
                pair("client_id", "native-fixture"),
                pair("redirect_uri", &query["redirect_uri"]),
                pair("code_verifier", &verifier),
                pair("resource", RESOURCE),
            ]
        );
    }

    #[test]
    fn callback_rejects_malformed_states_and_codes_and_allows_a_silent_issuer() {
        let state = "s".repeat(43);
        assert!(digest_state(&state).is_ok());
        assert!(digest_state(&"-_".repeat(21)).is_err());
        assert!(digest_state(&format!("{}-_", "s".repeat(41))).is_ok());
        for bad in [
            "s".repeat(42),
            "s".repeat(44),
            format!("{}+", "s".repeat(42)),
            format!("{}.", "s".repeat(42)),
            format!("{}=", "s".repeat(42)),
            String::new(),
        ] {
            assert!(digest_state(&bad).is_err(), "{bad}");
        }

        let (r, mut i) = documents();
        i["authorization_response_iss_parameter_supported"] = json!(false);
        let verified = verify(r, i).unwrap();
        let fixture = scope();
        let (consent, pending) = verified
            .start(fixture.clone(), "https://hoot.example.test/", 20)
            .unwrap();
        let state = consent
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned();
        let stored = Zeroizing::new(serde_json::to_string(&pending).unwrap());
        let redeem = |code: &str, iss: Option<&str>| {
            serde_json::from_str::<Pending>(&stored)
                .unwrap()
                .redeem(&fixture, &verified, &state, code, iss, 20)
        };
        // An issuer that does not announce the parameter may leave it out, but
        // a wrong one is still refused.
        assert!(redeem("example-code", None).is_ok());
        assert!(redeem("example-code", Some(ISSUER)).is_ok());
        assert!(redeem("example-code", Some("https://other.example.test/tenant")).is_err());
        assert!(redeem(&"c".repeat(4096), None).is_ok());
        for bad in [
            String::new(),
            "c".repeat(4097),
            "two words".to_owned(),
            "line\nbreak".to_owned(),
            "caf\u{e9}".to_owned(),
        ] {
            assert!(redeem(&bad, None).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn callback_rejects_changed_scope_wrong_state_expiry_and_issuer_mixup() {
        let (r, i) = documents();
        let verified = verify(r, i).unwrap();
        let fixture = scope();
        let (consent, pending) = verified
            .start(fixture.clone(), "https://hoot.example.test/", 20)
            .unwrap();
        let state = consent
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned();
        let stored = Zeroizing::new(serde_json::to_string(&pending).unwrap());
        let redeem = |scope: &Scope, candidate: &str, iss: Option<&str>, now| {
            serde_json::from_str::<Pending>(&stored).unwrap().redeem(
                scope,
                &verified,
                candidate,
                "example-code",
                iss,
                now,
            )
        };
        let mut stale = fixture.clone();
        stale.connection_revision += 1;
        assert!(redeem(&stale, &state, Some(ISSUER), 20).is_err());
        stale = fixture.clone();
        stale.application_revision += 1;
        assert!(redeem(&stale, &state, Some(ISSUER), 20).is_err());
        stale = fixture.clone();
        stale.dashboard_session = Uuid::new_v4().to_string();
        assert!(redeem(&stale, &state, Some(ISSUER), 20).is_err());
        assert!(redeem(&fixture, &"x".repeat(43), Some(ISSUER), 20).is_err());
        assert!(redeem(&fixture, &state, Some(ISSUER), 620).is_err());
        assert!(redeem(&fixture, &state, None, 20).is_err());
        assert!(
            redeem(
                &fixture,
                &state,
                Some("https://other.example.test/tenant"),
                20
            )
            .is_err()
        );
    }
}
