//! Data-only boundary for an admin-created native MCP connection. The draft
//! cannot carry scripts, destinations chosen by a tool, or credential values.
//! A caller must separately verify admin ownership and workspace egress
//! policy, resolve DNS, then build the exact-target transport from the pin.
use super::super::manifest;
use anyhow::{Context, Result, ensure};
use mcp_http::header::{HeaderMap, HeaderName, HeaderValue};
use rmcp::transport::{
    StreamableHttpClientTransport,
    streamable_http_client::{StreamableHttpClient, StreamableHttpClientTransportConfig},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_HEADERS: usize = 4;
const MAX_HEADER_BYTES: usize = 8192;
const MAX_ENDPOINT_BYTES: usize = 1024;
const MAX_RESOLVED_ADDRESSES: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Draft {
    pub(crate) display_name: String,
    pub(crate) endpoint: String,
    pub(crate) auth: AuthDraft,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AuthDraft {
    None,
    Headers { names: Vec<String> },
    // Only the server can resolve this reference to a workspace-owned app,
    // issuer, resource-bound user grant and token. Linking alone gives no
    // native MCP authorization, and this field never accepts raw OAuth URLs.
    OauthApp { app_id: Uuid },
}

pub(crate) struct Validated {
    display_name: String,
    endpoint: Url,
    origin: String,
    auth: AuthDraft,
}

impl Draft {
    pub(crate) fn validate(mut self) -> Result<Validated> {
        ensure!(
            !self.display_name.is_empty()
                && self.display_name.trim() == self.display_name
                && self.display_name.len() <= 80
                && !self.display_name.chars().any(char::is_control),
            "invalid MCP connection display name"
        );
        ensure!(
            self.endpoint.len() <= MAX_ENDPOINT_BYTES,
            "MCP endpoint is too long"
        );
        let endpoint = manifest::endpoint(&self.endpoint)?;
        let domain = endpoint.domain().context("MCP requires a DNS hostname")?;
        ensure!(
            endpoint.port().is_none()
                && domain.contains('.')
                && !domain.ends_with('.')
                && ![
                    "localhost",
                    "local",
                    "internal",
                    "test",
                    "invalid",
                    "onion",
                    "arpa"
                ]
                .iter()
                .any(|suffix| domain == *suffix || domain.ends_with(&format!(".{suffix}"))),
            "MCP requires an HTTPS service hostname on port 443"
        );
        ensure!(
            manifest::placeholders(endpoint.path())?.is_empty(),
            "MCP endpoint must have a fixed path"
        );
        match &mut self.auth {
            AuthDraft::None => {}
            AuthDraft::OauthApp { app_id } => {
                ensure!(!app_id.is_nil(), "OAuth app reference is missing");
            }
            AuthDraft::Headers { names } => {
                for name in names.iter_mut() {
                    name.make_ascii_lowercase();
                }
                ensure!(
                    (1..=MAX_HEADERS).contains(&names.len())
                        && names.iter().collect::<BTreeSet<_>>().len() == names.len()
                        && names.iter().all(|name| is_credential_header(name)),
                    "MCP header credentials need distinct lowercase authentication header names"
                );
            }
        }
        let origin = endpoint.origin().ascii_serialization();
        Ok(Validated {
            display_name: self.display_name,
            endpoint,
            origin,
            auth: self.auth,
        })
    }
}

// Credential bindings are not arbitrary routing/HTTP features. Preserve a
// generic custom-key option without allowing Cookie, Proxy-Authorization,
// Host, Origin, MCP routing headers, forwarded shapes or session headers.
fn is_credential_header(name: &str) -> bool {
    if matches!(
        name,
        "authorization" | "api-key" | "x-api-key" | "dd-api-key" | "dd-application-key"
    ) {
        return true;
    }
    name.len() <= 64
        && name.starts_with("x-")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && ["-key", "-token", "-secret"]
            .iter()
            .any(|s| name.ends_with(s))
        && ![
            "x-forwarded-",
            "x-original-",
            "x-rewrite-",
            "x-envoy-",
            "x-mcp-",
            "x-proxy-",
            "x-hoot-",
            "x-admin-",
            "x-auth-request-",
            "x-internal-",
            "x-amz-",
        ]
        .iter()
        .any(|s| name.starts_with(s))
}

impl Validated {
    pub(crate) fn display_name(&self) -> &str {
        &self.display_name
    }

    pub(crate) fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn auth(&self) -> &AuthDraft {
        &self.auth
    }

    /// Credentials are fetched from the vault only for this approved
    /// workspace/connection/revision. This never returns any mixed-in
    /// request or model-supplied headers.
    pub(crate) fn headers(&self, saved: &BTreeMap<String, Zeroizing<String>>) -> Result<HeaderMap> {
        let names = match &self.auth {
            AuthDraft::None => &[][..],
            AuthDraft::Headers { names } => names.as_slice(),
            AuthDraft::OauthApp { .. } => anyhow::bail!("OAuth grant must be resolved by Hoot"),
        };
        ensure!(
            names.len() == saved.len(),
            "incorrect number of MCP credentials"
        );
        let mut headers = HeaderMap::new();
        for name in names {
            let secret = saved.get(name).context("missing MCP credential")?;
            ensure!(
                !secret.is_empty()
                    && secret.len() <= MAX_HEADER_BYTES
                    && secret.as_str().trim() == secret.as_str()
                    && secret
                        .bytes()
                        .all(|byte| byte == b' ' || byte.is_ascii_graphic()),
                "invalid MCP credential value"
            );
            let mut value =
                HeaderValue::from_str(secret).context("invalid MCP credential value")?;
            value.set_sensitive(true);
            headers.insert(HeaderName::from_bytes(name.as_bytes())?, value);
        }
        Ok(headers)
    }

    /// Called with the complete freshly resolved set for this *exact* DNS
    /// hostname, by a host-owned resolver after an origin-policy check. Never
    /// trust or filter-and-use a mixed public/private answer. The network
    /// transport must use this pin, not resolve the hostname again.
    pub(crate) fn pin(&self, observed: &[IpAddr]) -> Result<PinnedTarget> {
        ensure!(
            (1..=MAX_RESOLVED_ADDRESSES).contains(&observed.len())
                && observed.iter().copied().all(public_address),
            "MCP endpoint must resolve only to public addresses"
        );
        Ok(PinnedTarget {
            endpoint: self.endpoint.clone(),
            addrs: observed
                .iter()
                .map(|&ip| SocketAddr::new(ip, 443))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        })
    }
}

pub(crate) struct PinnedTarget {
    endpoint: Url,
    addrs: Vec<SocketAddr>,
}

impl PinnedTarget {
    pub(crate) fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    /// This transport owns the exact URL so its credential-bearing client
    /// cannot accidentally be reused for another destination. TLS checks the
    /// hostname, not the IP. Retries and redirects cannot escape the pin.
    pub(crate) fn transport(
        &self,
        credentials: HeaderMap,
        timeout: Duration,
        response_limit: usize,
    ) -> Result<StreamableHttpClientTransport<mcp_http::Client>> {
        self.transport_with(credentials, timeout, response_limit, |client| client)
    }

    /// The host can wrap the pinned client with a per-frame authorization
    /// guard without constructing a new or less restricted HTTP client.
    pub(super) fn transport_with<T: StreamableHttpClient>(
        &self,
        credentials: HeaderMap,
        timeout: Duration,
        response_limit: usize,
        wrap: impl FnOnce(mcp_http::Client) -> T,
    ) -> Result<StreamableHttpClientTransport<T>> {
        ensure!(
            (1..=256 * 1024).contains(&response_limit),
            "MCP transport limits are invalid"
        );
        let client = wrap(self.build_client(credentials, timeout)?);
        let config = StreamableHttpClientTransportConfig::with_uri(self.endpoint.as_str())
            .max_json_response_size(response_limit)
            .max_sse_event_size(response_limit)
            .max_error_response_size(0)
            .reinit_on_expired_session(false);
        Ok(StreamableHttpClientTransport::with_client(client, config))
    }

    /// Credentials-free probe of the reviewed resource; never read its body.
    pub(crate) async fn oauth_challenge(&self) -> Result<Option<String>> {
        let client = self.build_client(HeaderMap::new(), Duration::from_secs(3))?;
        let response = client
            .get(self.endpoint().clone())
            .header(
                mcp_http::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .send()
            .await
            .context("OAuth challenge unavailable")?;
        if response.status() != mcp_http::StatusCode::UNAUTHORIZED {
            return Ok(None);
        }
        super::native_oauth::advertised_resource_metadata(response.headers())
    }

    pub(crate) async fn oauth_json(
        &self,
        form: Option<&str>,
    ) -> anyhow::Result<Zeroizing<Vec<u8>>> {
        let client =
            self.build_client(mcp_http::header::HeaderMap::new(), Duration::from_secs(8))?;
        oauth_json_response(&client, self.endpoint(), form).await
    }

    pub(crate) async fn oauth_register(&self, payload: &Value) -> Result<Zeroizing<Vec<u8>>> {
        let client = self.build_client(HeaderMap::new(), Duration::from_secs(8))?;
        oauth_register_response(&client, self.endpoint(), payload).await
    }

    fn build_client(&self, credentials: HeaderMap, timeout: Duration) -> Result<mcp_http::Client> {
        ensure!(!timeout.is_zero(), "MCP transport timeout is invalid");
        ensure!(
            credentials.len() <= MAX_HEADERS
                && credentials.iter().all(|(name, value)| {
                    is_credential_header(name.as_str())
                        && value.is_sensitive()
                        && (1..=MAX_HEADER_BYTES).contains(&value.len())
                }),
            "MCP transport received an unreviewed credential binding"
        );
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            #[allow(deprecated, reason = "Use the same ring provider as the host and SQLx")]
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        Ok(mcp_http::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(mcp_http::redirect::Policy::none())
            .retry(mcp_http::retry::never())
            .connect_timeout(timeout.min(Duration::from_secs(5)))
            .timeout(timeout.min(Duration::from_secs(10)))
            .resolve_to_addrs(
                self.endpoint.domain().context("MCP DNS name unavailable")?,
                &self.addrs,
            )
            .default_headers(credentials)
            .build()
            .context("could not create pinned MCP transport")?)
    }
}

async fn oauth_json_response(
    client: &mcp_http::Client,
    endpoint: &Url,
    form: Option<&str>,
) -> Result<Zeroizing<Vec<u8>>> {
    let response = match form {
        None => client.get(endpoint.clone()),
        Some(form) => client
            .post(endpoint.clone())
            .header(
                mcp_http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form.to_owned()),
    }
    .header(mcp_http::header::ACCEPT, "application/json")
    .send()
    .await
    .map_err(|_| anyhow::anyhow!("OAuth transport failed"))?;
    bounded_oauth_response(response, mcp_http::StatusCode::OK).await
}

async fn oauth_register_response(
    client: &mcp_http::Client,
    endpoint: &Url,
    payload: &Value,
) -> Result<Zeroizing<Vec<u8>>> {
    let response = client
        .post(endpoint.clone())
        .header(mcp_http::header::ACCEPT, "application/json")
        .json(payload)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("OAuth registration transport failed"))?;
    bounded_oauth_response(response, mcp_http::StatusCode::CREATED).await
}

async fn bounded_oauth_response(
    mut response: mcp_http::Response,
    expected: mcp_http::StatusCode,
) -> Result<Zeroizing<Vec<u8>>> {
    let limit = 32 * 1024;
    ensure!(
        response.status() == expected
            && response
                .content_length()
                .is_none_or(|size| size <= limit as u64)
            && response
                .headers()
                .get(mcp_http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json")),
        "Invalid or oversized OAuth response"
    );
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("OAuth response failed"))?
    {
        ensure!(
            body.len() + chunk.len() <= limit,
            "OAuth response exceeds budget"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let raw = u32::from(ip);
            // Exclude private, loopback, link-local, CGNAT, IETF special use,
            // documentation, benchmarking, multicast and class E.
            ![
                (Ipv4Addr::new(0, 0, 0, 0), 8),
                (Ipv4Addr::new(10, 0, 0, 0), 8),
                (Ipv4Addr::new(100, 64, 0, 0), 10),
                (Ipv4Addr::new(127, 0, 0, 0), 8),
                (Ipv4Addr::new(169, 254, 0, 0), 16),
                (Ipv4Addr::new(172, 16, 0, 0), 12),
                (Ipv4Addr::new(192, 0, 0, 0), 24),
                (Ipv4Addr::new(192, 0, 2, 0), 24),
                (Ipv4Addr::new(192, 88, 99, 0), 24),
                (Ipv4Addr::new(192, 168, 0, 0), 16),
                (Ipv4Addr::new(198, 18, 0, 0), 15),
                (Ipv4Addr::new(198, 51, 100, 0), 24),
                (Ipv4Addr::new(203, 0, 113, 0), 24),
                (Ipv4Addr::new(224, 0, 0, 0), 3),
            ]
            .into_iter()
            .any(|(network, prefix)| raw >> (32 - prefix) == u32::from(network) >> (32 - prefix))
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            // Only ordinary global unicast. Deny IETF reserved allocations,
            // documentation and 6to4. This also excludes mapped IPv4, ULA,
            // link-local and NAT64 prefixes.
            a & 0xe000 == 0x2000
                && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
                && a != 0x2002
                && !(a == 0x3fff && b & 0xf000 == 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn draft(endpoint: &str, auth: Value) -> Result<Validated> {
        serde_json::from_value::<Draft>(json!({
            "display_name": "Example MCP",
            "endpoint": endpoint,
            "auth": auth,
        }))?
        .validate()
    }

    #[test]
    fn admits_only_a_canonical_public_https_route_for_review() {
        let target = draft("https://mcp.example.com/mcp", json!({"kind":"none"})).unwrap();
        assert_eq!(target.display_name(), "Example MCP");
        assert_eq!(target.origin(), "https://mcp.example.com");
        assert_eq!(target.endpoint().path(), "/mcp");
        assert_eq!(target.auth(), &AuthDraft::None);
        for url in [
            "http://mcp.example.com/mcp",
            "https://mcp.example.com:8080/mcp",
            "https://mcp.example.com/mcp?apiKey=secret",
            "https://mcp.example.com/mcp#fragment",
            "https://user@mcp.example.com/mcp",
            "https://127.0.0.1/mcp",
            "https://[::ffff:127.0.0.1]/mcp",
            "https://kube.default.svc.local/mcp",
            "https://localhost/mcp",
            "https://mcp.example.com./mcp",
            "https://mcp.example.com/a/%2e%2e/mcp",
            "https://mcp.example.com/a%2fmcp",
            "https://mcp.example.com/{server}",
        ] {
            assert!(draft(url, json!({"kind":"none"})).is_err(), "{url}");
        }
    }

    #[test]
    fn saved_credentials_must_match_oauth_can_only_be_a_reference() {
        let url = "https://mcp.example.com/mcp";
        let target = draft(
            url,
            json!({"kind":"headers","names":["dd-api-key","dd-application-key"]}),
        )
        .unwrap();
        let mut saved = BTreeMap::from([
            ("dd-api-key".into(), Zeroizing::new("fixture-a".to_owned())),
            (
                "dd-application-key".into(),
                Zeroizing::new("fixture-b".to_owned()),
            ),
        ]);
        assert!(
            draft(
                url,
                json!({"kind":"headers","names":["DD-API-Key","dd-api-key"]})
            )
            .is_err()
        );
        let uppercase = draft(url, json!({"kind":"headers","names":["X-Vendor-Api-Key"]})).unwrap();
        assert_eq!(
            uppercase.auth(),
            &AuthDraft::Headers {
                names: vec!["x-vendor-api-key".into()]
            }
        );
        let headers = target.headers(&saved).unwrap();
        assert!(headers["dd-api-key"].is_sensitive());
        assert!(headers["dd-application-key"].is_sensitive());
        saved.insert(
            "dd-api-key".into(),
            Zeroizing::new("wrong\r\nHost: other".into()),
        );
        assert!(target.headers(&saved).is_err());
        assert!(target.headers(&BTreeMap::new()).is_err());
        for name in [
            "Cookie",
            "X-Forwarded-For",
            "connection",
            "transfer-encoding",
            "content-length",
            "mcp-protocol-version",
            "x-mcp-run-token",
            "x-hoot-approval-key",
            "host",
            "authorization ",
            "mcp-session-id",
            "proxy-authorization",
            "x-forwarded-token",
            "x-hoot-key",
        ] {
            assert!(draft(url, json!({"kind":"headers","names":[name]})).is_err());
        }
        assert!(
            draft(
                url,
                json!({"kind":"headers","names":["authorization","authorization"]})
            )
            .is_err()
        );
        assert!(draft(url, json!({"kind":"oauth_app","app_id":Uuid::nil()})).is_err());
        let app = "30852a27-e6d4-49c2-a937-ca1f4aece6b1";
        let linked = draft(url, json!({"kind":"oauth_app","app_id":app})).unwrap();
        assert!(linked.headers(&BTreeMap::new()).is_err());
        assert!(
            draft(
                url,
                json!({"kind":"oauth_app","app_id":app,"token_url":"https://bad.example.com"})
            )
            .is_err()
        );
        assert!(
            draft(
                url,
                json!({"kind":"headers","names":["x-api-key"],"values":{"x-api-key":"secret"}})
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_local_metadata_and_mix_before_building_a_pin() {
        let target = draft("https://mcp.example.com/mcp", json!({"kind":"none"})).unwrap();
        let public = "1.1.1.1".parse().unwrap();
        let v6 = "2606:4700:4700::1111".parse().unwrap();
        let pin = target.pin(&[public, v6, public]).unwrap();
        assert_eq!(pin.endpoint(), target.endpoint());
        assert_eq!(pin.addrs.len(), 2);
        assert!(target.pin(&[]).is_err());
        for bad in [
            "0.0.0.0",
            "10.0.0.1",
            "100.100.100.200",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.2",
            "192.0.2.1",
            "192.168.0.1",
            "198.18.0.1",
            "224.0.0.1",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "fe80::1",
            "fd00::1",
            "2001:db8::1",
            "2002:7f00:1::",
        ] {
            assert!(
                target.pin(&[public, bad.parse().unwrap()]).is_err(),
                "{bad}"
            );
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn native_oauth_wire_is_bounded_and_does_not_follow_redirects() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }

    use axum::{
        Router,
        extract::Request,
        response::{IntoResponse, Redirect},
        routing::any,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let seen = std::sync::Arc::new(AtomicUsize::new(0));
    let unexpected = seen.clone();
    let router = Router::new()
        .route(
            "/metadata",
            any(|req: Request| async move {
                assert_eq!(req.method(), axum::http::Method::GET);
                assert!(
                    !req.headers()
                        .contains_key(axum::http::header::AUTHORIZATION)
                );
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/json; charset=utf-8",
                    )],
                    r#"{"issuer":"https://fixtures.example.org/"}"#,
                )
            }),
        )
        .route(
            "/token",
            any(|req: Request| async move {
                assert_eq!(req.method(), axum::http::Method::POST);
                assert_eq!(
                    req.headers()[axum::http::header::CONTENT_TYPE],
                    "application/x-www-form-urlencoded"
                );
                assert!(
                    !req.headers()
                        .contains_key(axum::http::header::AUTHORIZATION)
                );
                let data = axum::body::to_bytes(req.into_body(), 200).await.unwrap();
                assert_eq!(data.as_ref(), b"code=fixture-code");
                Redirect::temporary("/unexpected")
            }),
        )
        .route(
            "/register",
            any(|req: Request| async move {
                assert_eq!(req.method(), axum::http::Method::POST);
                assert!(
                    !req.headers()
                        .contains_key(axum::http::header::AUTHORIZATION)
                );
                assert_eq!(
                    req.headers()[axum::http::header::CONTENT_TYPE],
                    "application/json"
                );
                let data = axum::body::to_bytes(req.into_body(), 1024).await.unwrap();
                let value: Value = serde_json::from_slice(&data).unwrap();
                assert_eq!(
                    value["redirect_uris"],
                    serde_json::json!(["https://fixtures.example.org/callback"])
                );
                assert_eq!(value["token_endpoint_auth_method"], "none");
                (
                    axum::http::StatusCode::CREATED,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    r#"{"client_id":"public"}"#,
                )
            }),
        )
        .route(
            "/oversize",
            any(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    " ".repeat(32 * 1024 + 1),
                )
            }),
        )
        .route(
            "/unexpected",
            any(move || {
                let unexpected = unexpected.clone();
                async move {
                    unexpected.fetch_add(1, Ordering::Relaxed);
                    axum::http::StatusCode::OK.into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = mcp_http::Client::builder()
        .no_proxy()
        .retry(mcp_http::retry::never())
        .redirect(mcp_http::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    assert!(
        oauth_json_response(&client, &base.join("metadata").unwrap(), None)
            .await
            .is_ok()
    );
    assert!(
        oauth_json_response(
            &client,
            &base.join("token").unwrap(),
            Some("code=fixture-code")
        )
        .await
        .is_err()
    );
    assert!(
        oauth_json_response(&client, &base.join("oversize").unwrap(), None)
            .await
            .is_err()
    );
    let receipt = oauth_register_response(&client,&base.join("register").unwrap(), &serde_json::json!({
        "redirect_uris":["https://fixtures.example.org/callback"], "token_endpoint_auth_method":"none",
    })).await.unwrap();
    assert_eq!(&receipt[..], br#"{"client_id":"public"}"#);
    assert_eq!(seen.load(Ordering::Relaxed), 0);
    task.abort();
}
