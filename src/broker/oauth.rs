//! Authorization-code OAuth for declared plugins. State is single-use and
//! stored as a digest in PostgreSQL, so consent may start on one replica and
//! finish on another. Tokens are bound to the workspace, plugin and connection
//! by the encrypted store. Refresh is serialized under a row lock and rereads
//! the grant, so concurrent replicas rotate a refresh token once.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use super::{
    Broker, connection_id,
    credential::text,
    manifest::{Access, Credential, Declaration},
    state_digest,
    store::Pending,
};

pub(crate) mod registration;

const STATE_TTL: i64 = 600;
/// Refresh when the access token has less than this many seconds left.
const MARGIN: i64 = 120;

/// Keep this stable: providers register it as the redirect URI.
pub(crate) fn redirect_uri(public_url: &str, plugin: &str) -> String {
    format!("{public_url}/auth/plugins/{plugin}/callback")
}

#[derive(Serialize, Deserialize)]
struct Token {
    access: String,
    refresh: Option<String>,
    expires: i64,
    writes: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resource: Option<String>,
}

impl Drop for Token {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access.zeroize();
        if let Some(r) = &mut self.refresh {
            r.zeroize();
        }
    }
}

pub(crate) fn write_consent(raw: &str) -> bool {
    Token::decode(raw).is_ok_and(|token| token.writes)
}

impl Token {
    fn parse(
        data: &Value,
        writes: bool,
        previous: Option<&str>,
        resource: Option<String>,
    ) -> Result<Self> {
        let get = |name: &str| {
            data[name]
                .as_str()
                .filter(|s| {
                    !s.is_empty() && s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic())
                })
                .map(str::to_owned)
        };
        let expires = match data.get("expires_in") {
            None | Some(Value::Null) => i64::MAX,
            Some(ttl) => {
                let ttl = ttl
                    .as_i64()
                    .filter(|n| *n > MARGIN)
                    .context("invalid expiry")?;
                Utc::now()
                    .timestamp()
                    .checked_add(ttl)
                    .context("invalid expiry")?
            }
        };
        Ok(Self {
            access: get("access_token").context("missing access token")?,
            // Providers that do not rotate refresh tokens omit a new one.
            refresh: get("refresh_token").or_else(|| previous.map(str::to_owned)),
            expires,
            writes,
            resource,
        })
    }
    fn encode(&self) -> Result<Zeroizing<String>> {
        Ok(Zeroizing::new(serde_json::to_string(self)?))
    }
    fn decode(raw: &str) -> Result<Self> {
        serde_json::from_str(raw).context("invalid stored grant")
    }
    fn fresh(&self) -> bool {
        self.expires > Utc::now().timestamp() + MARGIN
    }
    fn header(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("Bearer {}", self.access))
    }
}

struct Client<'a> {
    authorization_url: &'a str,
    token_url: &'a str,
    scopes: &'a [String],
    write_scopes: &'a [String],
    pkce: bool,
    separator: &'a str,
    public_client: bool,
    allow_write_without_scope: bool,
    resource: Option<&'a str>,
}

fn client(declaration: &Declaration) -> Result<Client<'_>> {
    match &declaration.credential {
        Credential::Oauth2 {
            authorization_url,
            token_url,
            scopes,
            write_scopes,
            pkce,
            separator,
            public_client,
            allow_write_without_scope,
            resource,
            ..
        } => Ok(Client {
            authorization_url,
            token_url,
            scopes,
            write_scopes,
            pkce: *pkce,
            separator,
            public_client: *public_client,
            allow_write_without_scope: *allow_write_without_scope,
            resource: resource.as_deref(),
        }),
        _ => bail!("plugin does not use OAuth"),
    }
}

struct Credentials {
    id: String,
    secret: Option<Zeroizing<String>>,
    resource: Option<String>,
    binding: Option<String>,
}

impl Credentials {
    fn append<'a>(&'a self, form: &mut Vec<(&'a str, &'a str)>) {
        form.push(("client_id", &self.id));
        if let Some(secret) = &self.secret {
            form.push(("client_secret", secret));
        }
        if let Some(resource) = &self.resource {
            form.push(("resource", resource));
        }
    }

    // Bind the single-use state to the reviewed destination across replicas.
    fn state(&self, nonce: &str) -> String {
        if let Some(binding) = &self.binding {
            return format!(
                "{nonce}.{}",
                state_digest(&format!(
                    "{nonce}\n{}\n{binding}\n{}",
                    self.id,
                    self.resource.as_deref().unwrap_or_default()
                ))
            );
        }
        match &self.resource {
            Some(resource) => format!(
                "{nonce}.{}",
                super::state_digest(&format!("{nonce}\n{}\n{resource}", self.id))
            ),
            None => nonce.to_owned(),
        }
    }
}

async fn secrets(
    broker: &Broker,
    declaration: &Declaration,
    connection: &str,
    spec: &Client<'_>,
) -> Result<Credentials> {
    let plugin = &declaration.plugin;
    let fields = broker
        .store()?
        .fields(plugin, connection)
        .await?
        .context("configure the OAuth client first")?;
    let binding = if fields.contains_key("registration_binding") {
        let runtime = broker
            .runtime
            .as_ref()
            .context("missing installed client")?;
        let request = registration::Request::new(broker, plugin, runtime.public_url())?;
        ensure!(
            text(&fields, "registration_binding")? == request.binding,
            "OAuth client requires review"
        );
        Some(request.binding)
    } else {
        None
    };
    let resource = if let Some(template) = spec.resource {
        let params = broker.route_params(declaration, connection).await?;
        let op = declaration
            .operations
            .values()
            .next()
            .context("missing operation")?;
        let route = template
            .strip_prefix(&op.origin)
            .context("unapproved resource")?;
        Some(super::fill(&op.origin, route, |k| params[k].as_str().map(str::to_owned))?.to_string())
    } else {
        None
    };
    Ok(Credentials {
        binding,
        id: text(&fields, "client_id")?.to_owned(),
        secret: if spec.public_client {
            None
        } else {
            Some(Zeroizing::new(text(&fields, "client_secret")?.to_owned()))
        },
        resource,
    })
}

/// Begin consent for one plugin connection. Returns the provider URL.
pub(crate) async fn start(
    broker: &Broker,
    plugin: &str,
    connection: &str,
    session: &str,
    writes: bool,
    public_url: &str,
) -> Result<Url> {
    ensure!(connection_id(connection), "invalid connection");
    let declaration = broker.registry.get(plugin)?;
    let spec = client(declaration)?;
    let credentials = secrets(broker, declaration, connection, &spec).await?;
    let mut url = super::manifest::endpoint(spec.authorization_url)?;
    let state = credentials.state(&URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
    let mut verifier = None;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("client_id", &credentials.id)
            .append_pair("redirect_uri", &redirect_uri(public_url, plugin))
            .append_pair("response_type", "code")
            .append_pair("state", &state);
        if let Some(resource) = &credentials.resource {
            query.append_pair("resource", resource);
        }
        let mut scopes = spec.scopes.to_vec();
        if writes {
            ensure!(
                !spec.write_scopes.is_empty() || spec.allow_write_without_scope,
                "plugin declares no write scope"
            );
            scopes.extend_from_slice(spec.write_scopes);
        }
        if !scopes.is_empty() {
            query.append_pair("scope", &scopes.join(spec.separator));
        }
        if spec.pkce {
            let v = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes()));
            query
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
            verifier = Some(Zeroizing::new(v));
        }
    }
    broker
        .store()?
        .put_state(
            &state_digest(&state),
            Pending {
                plugin: plugin.into(),
                connection: connection.into(),
                session: session.into(),
                writes,
                verifier,
                expires: Utc::now().timestamp() + STATE_TTL,
            },
        )
        .await?;
    Ok(url)
}

/// Finish consent at `/auth/plugins/{plugin}/callback`. The state must have
/// been minted for this plugin and dashboard session and is consumed before
/// the code is redeemed, so a replayed callback cannot change anything.
pub(crate) async fn finish(
    broker: &Broker,
    plugin: &str,
    session: &str,
    state: &str,
    code: &str,
    public_url: &str,
) -> Result<()> {
    ensure!(!state.is_empty() && state.len() <= 128, "invalid state");
    let pending = broker
        .store()?
        .take_state(
            &state_digest(state),
            plugin,
            session,
            Utc::now().timestamp(),
        )
        .await?
        .context("invalid or expired state")?;
    ensure!(!code.is_empty() && code.len() <= 4096, "invalid code");
    let declaration = broker.registry.get(plugin)?;
    let spec = client(declaration)?;
    ensure!(spec.pkce == pending.verifier.is_some(), "invalid state");
    let credentials = secrets(broker, declaration, &pending.connection, &spec).await?;
    ensure!(
        credentials.state(state.split('.').next().unwrap_or_default()) == state,
        "changed OAuth destination"
    );
    let uri = redirect_uri(public_url, plugin);
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", uri.as_str()),
    ];
    credentials.append(&mut form);
    if let Some(v) = &pending.verifier {
        form.push(("code_verifier", v.as_str()));
    }
    let data = broker.token(spec.token_url, &form, None).await?;
    let token = Token::parse(&data, pending.writes, None, credentials.resource)?;
    broker
        .store()?
        .save_grant(plugin, &pending.connection, &token.encode()?)
        .await
}

/// The Authorization header for a request, refreshing near expiry.
pub(super) async fn authorization(
    broker: &Broker,
    declaration: &Declaration,
    connection: &str,
    access: Access,
    target: &Url,
) -> Result<Zeroizing<String>> {
    let plugin = declaration.plugin.as_str();
    let raw = broker
        .store()?
        .grant(plugin, connection)
        .await?
        .context("connection has no grant")?;
    let spec = client(declaration)?;
    let expected = spec.resource.map(|_| target.as_str());
    let token = Token::decode(&raw)?;
    ensure!(
        token.resource.as_deref() == expected,
        "OAuth resource changed"
    );
    ensure!(
        access == Access::Read || token.writes,
        "connection was not granted write access"
    );
    if token.fresh() {
        return Ok(token.header());
    }
    // Load the client before locking. Never wait on another store call while
    // holding the refresh lock.
    let credentials = secrets(broker, declaration, connection, &spec).await?;
    ensure!(
        credentials.resource.as_deref() == expected,
        "OAuth settings changed"
    );
    let lock = broker.store()?.lock_grant(plugin, connection).await?;
    let current = Token::decode(lock.current().context("connection has no grant")?)?;
    ensure!(
        current.resource.as_deref() == expected,
        "OAuth resource changed"
    );
    ensure!(
        access == Access::Read || current.writes,
        "write consent changed"
    );
    if current.fresh() {
        return Ok(current.header());
    }
    let refresh = current
        .refresh
        .as_deref()
        .context("grant cannot be refreshed")?;
    let mut form = vec![("grant_type", "refresh_token"), ("refresh_token", refresh)];
    credentials.append(&mut form);
    let data = broker.token(spec.token_url, &form, None).await?;
    let next = Token::parse(&data, current.writes, Some(refresh), credentials.resource)?;
    lock.replace(&next.encode()?).await?;
    Ok(next.header())
}

impl super::manifest::Registration {
    fn metadata_url(&self) -> Result<String> {
        let issuer = Url::parse(&self.issuer)?;
        Ok(format!(
            "{}{}{}",
            issuer.origin().ascii_serialization(),
            "/.well-known/oauth-authorization-server",
            issuer.path().strip_suffix('/').unwrap_or(issuer.path())
        ))
    }

    fn verify_metadata(&self, document: &Value) -> Result<()> {
        ensure!(
            document["issuer"] == self.issuer
                && document["registration_endpoint"] == self.registration_endpoint,
            "OAuth registration metadata requires review"
        );
        Ok(())
    }

    /// Resolve only after admission. Discovery can confirm a pin, never replace it.
    pub(crate) async fn verified_endpoint(&self, http: &reqwest::Client) -> Result<&str> {
        if self.source == super::manifest::RegistrationSource::Metadata {
            let metadata = super::receive(
                http.get(self.metadata_url()?),
                64 * 1024,
                std::time::Duration::from_secs(8),
            )
            .await?;
            self.verify_metadata(&metadata)?;
        }
        Ok(&self.registration_endpoint)
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn issuer_metadata_confirms_the_exact_reviewed_destination() -> Result<()> {
        let issuer = "https://auth.example/org/";
        let endpoint = "https://api.example/register";
        let r: super::super::manifest::Registration = serde_json::from_value(json!({
            "source":"metadata","issuer":issuer,"registration_endpoint":endpoint,"token_endpoint_auth_method":"none"
        }))?;
        assert_eq!(
            r.metadata_url()?,
            "https://auth.example/.well-known/oauth-authorization-server/org"
        );
        r.verify_metadata(&json!({"issuer":issuer,"registration_endpoint":endpoint}))?;
        for document in [
            json!({"issuer":issuer}),
            json!({"issuer":"https://auth.example/org","registration_endpoint":endpoint}),
            json!({"issuer":issuer,"registration_endpoint":"https://api.example/new"}),
            json!({"issuer":issuer,"registration_endpoint":"https://other.example/register"}),
        ] {
            assert!(r.verify_metadata(&document).is_err());
        }
        Ok(())
    }
}

#[cfg(test)]
mod grant_tests {
    use super::*;
    use serde_json::json;

    fn parsed(change: &dyn Fn(&mut Value), previous: Option<&str>) -> Result<Token> {
        let mut data = json!({"access_token":"access","refresh_token":"refresh","expires_in":121});
        change(&mut data);
        Token::parse(&data, true, previous, Some("resource".into()))
    }

    #[test]
    fn token_rule_edges() -> Result<()> {
        let now = Utc::now().timestamp();
        let token = parsed(&|_| {}, None)?;
        assert!((now + 121..=now + 123).contains(&token.expires));
        assert!(token.writes && token.resource.as_deref() == Some("resource"));
        assert_eq!(token.refresh.as_deref(), Some("refresh"));
        // A token without a lifetime never expires and is never refreshed.
        let token = parsed(&|data| data["expires_in"] = json!(null), None)?;
        assert_eq!(token.expires, i64::MAX);
        assert!(token.fresh());
        let token = parsed(
            &|data| drop(data.as_object_mut().unwrap().remove("expires_in")),
            None,
        )?;
        assert_eq!(token.expires, i64::MAX);
        // A missing or unusable refresh token keeps the one already held.
        for refresh in [json!(null), json!(""), json!("two words"), json!(7)] {
            let change = |data: &mut Value| data["refresh_token"] = refresh.clone();
            assert_eq!(
                parsed(&change, Some("held"))?.refresh.as_deref(),
                Some("held")
            );
            assert_eq!(parsed(&change, None)?.refresh, None);
        }
        assert_eq!(
            parsed(&|_| {}, Some("held"))?.refresh.as_deref(),
            Some("refresh")
        );
        let long = "a".repeat(4096);
        assert!(parsed(&|data| data["access_token"] = json!(long), None).is_ok());
        assert!(parsed(&|data| data["token_type"] = json!("mac"), None).is_ok());
        for (key, bad) in [
            ("access_token", json!("a".repeat(4097))),
            ("access_token", json!("")),
            ("access_token", json!("two words")),
            ("access_token", json!("line\nbreak")),
            ("access_token", json!(7)),
            ("access_token", json!(null)),
            ("expires_in", json!(120)),
            ("expires_in", json!(0)),
            ("expires_in", json!(-5)),
            ("expires_in", json!("3600")),
            ("expires_in", json!(3600.5)),
            ("expires_in", json!(i64::MAX)),
        ] {
            assert!(
                parsed(&|data| data[key] = bad.clone(), None).is_err(),
                "{key}: {bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn stored_grants_keep_their_format() -> Result<()> {
        let token = Token::decode(r#"{"access":"a","refresh":null,"expires":5,"writes":false}"#)?;
        assert!(!token.fresh() && token.resource.is_none());
        assert_eq!(
            token.encode()?.as_str(),
            r#"{"access":"a","refresh":null,"expires":5,"writes":false}"#
        );
        assert_eq!(token.header().as_str(), "Bearer a");
        let token = Token::decode(
            r#"{"access":"a","refresh":"r","expires":5,"writes":true,"resource":"https://api.example/mcp"}"#,
        )?;
        assert_eq!(
            token.encode()?.as_str(),
            r#"{"access":"a","refresh":"r","expires":5,"writes":true,"resource":"https://api.example/mcp"}"#
        );
        assert!(write_consent(&token.encode()?));
        assert!(!write_consent("not a grant"));
        Ok(())
    }
}
