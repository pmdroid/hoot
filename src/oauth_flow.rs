//! The one authorization-code flow behind every OAuth connection Hoot makes.
//!
//! Hoot asks another service for consent in four places. They share the steps
//! in this module: mint a state and a PKCE proof, build the consent URL,
//! check the callback, build the code and refresh token requests, validate
//! the token response and recognise a rejected refresh. What differs between
//! them is data, written down once in a [`Kind`]. A difference is never
//! settled by taking the looser rule: each kind keeps every check it had.
//!
//! Persistence is not here. Pending consents and grants keep their existing
//! tables and sealed formats, so each kind stores them through its own hooks:
//! the broker `Store` for plugin grants, the dashboard session and connection
//! credentials for workspace connections, the personal grant store, and the
//! sealed native MCP rows. Checks that only one kind has (destination
//! binding, issuer and resource metadata, client registration, the granted
//! scope set, the remote account) stay next to that storage.
#![allow(
    dead_code,
    reason = "the four flows move onto this module one at a time"
)]

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

/// Refresh when an access token has less than this many seconds left. The
/// kinds that refresh also refuse a token that starts with less.
pub(crate) const MARGIN: i64 = 120;
const MAX_CODE: usize = 4096;

/// Whether a token that expires at `expires` (Unix seconds) can still be used
/// without a refresh.
pub(crate) fn fresh(expires: i64) -> bool {
    expires > chrono::Utc::now().timestamp() + MARGIN
}

/// 32 random bytes as 43 URL-safe characters. Every random state and every
/// PKCE verifier is one of these.
pub(crate) fn nonce() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

/// A PKCE proof. Only S256 is ever offered.
pub(crate) struct Pkce {
    pub verifier: Zeroizing<String>,
    pub challenge: String,
}

impl Pkce {
    pub(crate) fn new() -> Self {
        let verifier = Zeroizing::new(nonce());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier,
            challenge,
        }
    }
}

/// How a kind forms its state and what a callback may present as one.
#[derive(Clone, Copy)]
pub(crate) enum State {
    /// A UUID kept in the dashboard session. The database compares it, so the
    /// callback value is not inspected first.
    Session,
    /// A nonce, optionally followed by a digest that binds the destination.
    /// One to 128 bytes.
    Bound,
    /// Exactly the 43 characters of a nonce. A digest comparison proves the
    /// rest.
    Nonce,
    /// Exactly the 43 URL-safe characters of a nonce.
    UrlSafeNonce,
}

impl State {
    pub(crate) fn mint(self) -> String {
        match self {
            Self::Session => uuid::Uuid::new_v4().to_string(),
            Self::Bound | Self::Nonce | Self::UrlSafeNonce => nonce(),
        }
    }

    pub(crate) fn accepts(self, raw: &str) -> bool {
        match self {
            Self::Session => true,
            Self::Bound => !raw.is_empty() && raw.len() <= 128,
            Self::Nonce => raw.len() == 43,
            Self::UrlSafeNonce => {
                raw.len() == 43
                    && raw
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }
        }
    }
}

/// One parameter of the consent URL after `client_id`, `redirect_uri` and
/// `response_type=code`, which always come first.
#[derive(Clone, Copy)]
pub(crate) enum Part {
    State,
    Scope,
    Pkce,
    Resource,
    /// The reviewed extra parameters of the provider, in their given order.
    Extra,
    Fixed(&'static str, &'static str),
}

/// One field of a token request.
#[derive(Clone, Copy)]
pub(crate) enum Field {
    GrantType,
    Code,
    RefreshToken,
    RedirectUri,
    ClientId,
    ClientSecret,
    Resource,
    Verifier,
}

/// Which characters and how many a token may have.
#[derive(Clone, Copy)]
pub(crate) enum Text {
    /// Printable ASCII without spaces, at most this many bytes.
    Graphic(usize),
    /// The bearer token alphabet with optional trailing padding, at most this
    /// many bytes.
    Token68(usize),
}

impl Text {
    pub(crate) fn accepts(self, value: &str) -> bool {
        match self {
            Self::Graphic(max) => {
                !value.is_empty()
                    && value.len() <= max
                    && value.bytes().all(|b| b.is_ascii_graphic())
            }
            Self::Token68(max) => {
                (1..=max).contains(&value.len())
                    && value
                        .trim_end_matches('=')
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
                    && !value.starts_with('=')
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshToken {
    /// The response must carry one.
    Required,
    /// Kept when present and well formed. The caller falls back to the one it
    /// already holds.
    Optional,
    /// Never read: the kind stores no refresh token.
    Unused,
}

#[derive(Clone, Copy)]
pub(crate) enum Scopes {
    /// The shared rule does not read `scope`. The kind judges the raw value.
    Unread,
    /// A stated scope is at most `max` bytes. The kind compares it with what
    /// it asked for.
    Text { required: bool, max: usize },
}

/// What a token response must look like.
#[derive(Clone, Copy)]
pub(crate) struct TokenRule {
    /// Applies to the access token and to a refresh token.
    pub text: Text,
    pub refresh: RefreshToken,
    /// Whether `expires_in` must be stated.
    pub lifetime_required: bool,
    /// A stated `expires_in` must be above this many seconds.
    pub lifetime_above: i64,
    /// Whether `token_type` must say bearer.
    pub bearer: bool,
    pub scope: Scopes,
}

/// The fields of a token response the rule looks at.
pub(crate) struct Presented<'a> {
    pub token_type: Option<&'a str>,
    pub access: &'a str,
    pub refresh: Option<&'a str>,
    pub expires_in: Option<i64>,
    pub scope: Option<&'a str>,
}

/// Why a token response was refused. Never carries provider text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Invalid {
    TokenType,
    Lifetime,
    AccessToken,
    RefreshToken,
    Scope,
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TokenType => "unsupported token type",
            Self::Lifetime => "invalid expiry",
            Self::AccessToken => "missing access token",
            Self::RefreshToken => "missing refresh token",
            Self::Scope => "invalid scope",
        })
    }
}

impl std::error::Error for Invalid {}

impl TokenRule {
    /// Check a token response. The order is fixed: token type, lifetime,
    /// access token, refresh token, scope.
    pub(crate) fn admits(&self, token: &Presented<'_>) -> Result<(), Invalid> {
        if self.bearer
            && !token
                .token_type
                .is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"))
        {
            return Err(Invalid::TokenType);
        }
        match token.expires_in {
            Some(seconds) if seconds > self.lifetime_above => {}
            None if !self.lifetime_required => {}
            _ => return Err(Invalid::Lifetime),
        }
        if !self.text.accepts(token.access) {
            return Err(Invalid::AccessToken);
        }
        match (self.refresh, token.refresh) {
            (RefreshToken::Unused, _) | (RefreshToken::Optional, None) => {}
            (_, Some(refresh)) if self.text.accepts(refresh) => {}
            _ => return Err(Invalid::RefreshToken),
        }
        match (self.scope, token.scope) {
            (Scopes::Unread, _) => {}
            (Scopes::Text { max, .. }, Some(scope)) if scope.len() <= max => {}
            (
                Scopes::Text {
                    required: false, ..
                },
                None,
            ) => {}
            _ => return Err(Invalid::Scope),
        }
        Ok(())
    }
}

/// A validated token response.
pub(crate) struct Tokens {
    pub access: Zeroizing<String>,
    pub refresh: Option<Zeroizing<String>>,
    /// Unix seconds. `None` when the provider stated no lifetime.
    pub expires: Option<i64>,
}

/// The per-kind settings of the flow.
pub(crate) struct Kind {
    pub state: State,
    /// Whether an authorization code must be printable ASCII without spaces.
    /// It is always one to 4096 bytes.
    pub graphic_code: bool,
    pub authorize: &'static [Part],
    pub exchange: &'static [Field],
    /// Empty when the kind never refreshes.
    pub refresh: &'static [Field],
    pub token: TokenRule,
}

/// Workspace connections of the first providers: state in the dashboard
/// session, a confidential client, PKCE where the provider declares it, and a
/// rotating refresh token that must always be returned.
pub(crate) const WORKSPACE: Kind = Kind {
    state: State::Session,
    graphic_code: false,
    authorize: &[Part::State, Part::Extra, Part::Scope, Part::Pkce],
    exchange: &[
        Field::ClientId,
        Field::ClientSecret,
        Field::GrantType,
        Field::Code,
        Field::RedirectUri,
        Field::Verifier,
    ],
    refresh: &[
        Field::ClientId,
        Field::ClientSecret,
        Field::GrantType,
        Field::RefreshToken,
    ],
    token: TokenRule {
        text: Text::Graphic(usize::MAX),
        refresh: RefreshToken::Required,
        lifetime_required: true,
        lifetime_above: MARGIN,
        bearer: false,
        scope: Scopes::Unread,
    },
};

/// Declared plugins: a state that can bind the reviewed destination, a public
/// or confidential client, an optional resource indicator, and tokens that
/// may neither expire nor rotate.
pub(crate) const PLUGIN: Kind = Kind {
    state: State::Bound,
    graphic_code: false,
    authorize: &[Part::State, Part::Resource, Part::Scope, Part::Pkce],
    exchange: &[
        Field::GrantType,
        Field::Code,
        Field::RedirectUri,
        Field::ClientId,
        Field::ClientSecret,
        Field::Resource,
        Field::Verifier,
    ],
    refresh: &[
        Field::GrantType,
        Field::RefreshToken,
        Field::ClientId,
        Field::ClientSecret,
        Field::Resource,
    ],
    token: TokenRule {
        text: Text::Graphic(4096),
        refresh: RefreshToken::Optional,
        lifetime_required: false,
        lifetime_above: MARGIN,
        bearer: false,
        scope: Scopes::Unread,
    },
};

/// A member's own account: a public client that always proves itself with
/// PKCE, asks for consent as the user every time, and accepts only a bearer
/// token with a refresh token, a stated lifetime and a stated scope.
pub(crate) const PERSONAL: Kind = Kind {
    state: State::Nonce,
    graphic_code: true,
    authorize: &[
        Part::Fixed("actor", "user"),
        Part::Scope,
        Part::Fixed("prompt", "consent"),
        Part::State,
        Part::Pkce,
    ],
    exchange: &[
        Field::GrantType,
        Field::ClientId,
        Field::RedirectUri,
        Field::Code,
        Field::Verifier,
    ],
    refresh: &[],
    token: TokenRule {
        text: Text::Graphic(4096),
        refresh: RefreshToken::Required,
        lifetime_required: true,
        lifetime_above: 60,
        bearer: true,
        scope: Scopes::Text {
            required: true,
            max: usize::MAX,
        },
    },
};

/// Native MCP connections: a public client with PKCE and a resource
/// indicator on both requests, and a short-lived bearer access token only.
pub(crate) const NATIVE_MCP: Kind = Kind {
    state: State::UrlSafeNonce,
    graphic_code: true,
    authorize: &[Part::State, Part::Pkce, Part::Resource, Part::Scope],
    exchange: &[
        Field::GrantType,
        Field::Code,
        Field::ClientId,
        Field::RedirectUri,
        Field::Verifier,
        Field::Resource,
    ],
    refresh: &[],
    token: TokenRule {
        text: Text::Token68(8000),
        refresh: RefreshToken::Unused,
        lifetime_required: true,
        lifetime_above: 0,
        bearer: true,
        scope: Scopes::Text {
            required: false,
            max: 2048,
        },
    },
};

/// What a consent URL is built from. The endpoint is already validated by
/// the kind's own rule.
pub(crate) struct Consent<'a> {
    pub endpoint: Url,
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
    pub state: &'a str,
    /// Already joined. `None` sends no scope.
    pub scope: Option<&'a str>,
    pub resource: Option<&'a str>,
    /// The S256 challenge. `None` sends no PKCE parameters.
    pub challenge: Option<&'a str>,
    pub extra: &'a [(&'a str, &'a str)],
}

/// The client a token request is made for.
pub(crate) struct Client<'a> {
    pub id: &'a str,
    /// `None` for a public client.
    pub secret: Option<&'a str>,
    pub resource: Option<&'a str>,
}

/// What a token request redeems.
pub(crate) enum Redeem<'a> {
    Code {
        code: &'a str,
        redirect_uri: &'a str,
        verifier: Option<&'a str>,
    },
    Refresh(&'a str),
}

/// Write consent was asked of a provider that declares no write scope.
#[derive(Debug)]
pub(crate) struct NoWriteScope;

impl std::fmt::Display for NoWriteScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("missing write scope")
    }
}

impl std::error::Error for NoWriteScope {}

/// The scopes to ask for, joined for the consent URL. Write consent adds the
/// write scopes and is refused when there are none, unless the declaration
/// allows a write without a scope.
pub(crate) fn requested_scope(
    read: &[String],
    write: &[String],
    writes: bool,
    scopeless_writes: bool,
    separator: &str,
) -> Result<Option<String>, NoWriteScope> {
    let mut scopes = read.to_vec();
    if writes {
        if write.is_empty() && !scopeless_writes {
            return Err(NoWriteScope);
        }
        scopes.extend_from_slice(write);
    }
    Ok((!scopes.is_empty()).then(|| scopes.join(separator)))
}

/// A provider's definite answer that a refresh token is no longer valid.
pub(crate) fn refresh_rejected(body: &Value) -> bool {
    matches!(
        body["error"].as_str(),
        Some("invalid_grant" | "bad_refresh_token")
    )
}

impl Kind {
    pub(crate) fn authorization_url(&self, request: Consent<'_>) -> Url {
        let mut url = request.endpoint;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("client_id", request.client_id)
                .append_pair("redirect_uri", request.redirect_uri)
                .append_pair("response_type", "code");
            for part in self.authorize {
                match *part {
                    Part::State => {
                        query.append_pair("state", request.state);
                    }
                    Part::Scope => {
                        if let Some(scope) = request.scope {
                            query.append_pair("scope", scope);
                        }
                    }
                    Part::Pkce => {
                        if let Some(challenge) = request.challenge {
                            query
                                .append_pair("code_challenge", challenge)
                                .append_pair("code_challenge_method", "S256");
                        }
                    }
                    Part::Resource => {
                        if let Some(resource) = request.resource {
                            query.append_pair("resource", resource);
                        }
                    }
                    Part::Extra => {
                        for (name, value) in request.extra {
                            query.append_pair(name, value);
                        }
                    }
                    Part::Fixed(name, value) => {
                        query.append_pair(name, value);
                    }
                }
            }
        }
        url
    }

    /// Whether a callback's authorization code may be sent to the token
    /// endpoint.
    pub(crate) fn accepts_code(&self, code: &str) -> bool {
        !code.is_empty()
            && code.len() <= MAX_CODE
            && (!self.graphic_code || code.bytes().all(|b| b.is_ascii_graphic()))
    }

    /// The form of a token request, in this kind's field order. A field the
    /// client or the grant does not have is left out.
    pub(crate) fn token_form<'a>(
        &self,
        client: &Client<'a>,
        redeem: &Redeem<'a>,
    ) -> Vec<(&'static str, &'a str)> {
        let (layout, grant_type) = match redeem {
            Redeem::Code { .. } => (self.exchange, "authorization_code"),
            Redeem::Refresh(_) => (self.refresh, "refresh_token"),
        };
        layout
            .iter()
            .filter_map(|field| {
                Some(match (field, redeem) {
                    (Field::GrantType, _) => ("grant_type", grant_type),
                    (Field::Code, Redeem::Code { code, .. }) => ("code", *code),
                    (Field::RedirectUri, Redeem::Code { redirect_uri, .. }) => {
                        ("redirect_uri", *redirect_uri)
                    }
                    (Field::Verifier, Redeem::Code { verifier, .. }) => {
                        ("code_verifier", (*verifier)?)
                    }
                    (Field::RefreshToken, Redeem::Refresh(token)) => ("refresh_token", *token),
                    (Field::ClientId, _) => ("client_id", client.id),
                    (Field::ClientSecret, _) => ("client_secret", client.secret?),
                    (Field::Resource, _) => ("resource", client.resource?),
                    _ => return None,
                })
            })
            .collect()
    }

    /// Read and validate a token endpoint response against this kind's rule.
    /// For the kinds that receive the response as loose JSON. A refresh token
    /// that is optional and unusable is dropped, not refused.
    pub(crate) fn tokens(&self, data: &Value) -> Result<Tokens, Invalid> {
        let rule = &self.token;
        let expires_in = match data.get("expires_in") {
            None | Some(Value::Null) => None,
            // A lifetime that is not an integer is never above the minimum.
            Some(stated) => Some(stated.as_i64().unwrap_or(i64::MIN)),
        };
        let expires = match expires_in {
            Some(seconds) => Some(
                chrono::Utc::now()
                    .timestamp()
                    .checked_add(seconds)
                    .ok_or(Invalid::Lifetime)?,
            ),
            None => None,
        };
        let refresh = data["refresh_token"]
            .as_str()
            .filter(|token| rule.refresh != RefreshToken::Optional || rule.text.accepts(token));
        let scope = match data.get("scope") {
            Some(Value::String(scope)) => Some(scope.as_str()),
            None | Some(Value::Null) => None,
            Some(_) if matches!(rule.scope, Scopes::Unread) => None,
            Some(_) => return Err(Invalid::Scope),
        };
        let access = data["access_token"].as_str().unwrap_or_default();
        rule.admits(&Presented {
            token_type: data["token_type"].as_str(),
            access,
            refresh,
            expires_in,
            scope,
        })?;
        Ok(Tokens {
            access: Zeroizing::new(access.to_owned()),
            refresh: refresh
                .filter(|_| rule.refresh != RefreshToken::Unused)
                .map(|token| Zeroizing::new(token.to_owned())),
            expires,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KINDS: [(&str, &Kind); 4] = [
        ("workspace", &WORKSPACE),
        ("plugin", &PLUGIN),
        ("personal", &PERSONAL),
        ("native_mcp", &NATIVE_MCP),
    ];

    fn query(kind: &Kind, scope: Option<&str>, resource: Option<&str>, pkce: bool) -> String {
        kind.authorization_url(Consent {
            endpoint: Url::parse("https://issuer.example/authorize").unwrap(),
            client_id: "client",
            redirect_uri: "https://hoot.example/callback",
            state: "state",
            scope,
            resource,
            challenge: pkce.then_some("challenge"),
            extra: &[("audience", "api"), ("prompt", "login")],
        })
        .query()
        .unwrap()
        .to_owned()
    }

    const START: &str =
        "client_id=client&redirect_uri=https%3A%2F%2Fhoot.example%2Fcallback&response_type=code";
    const PKCE: &str = "code_challenge=challenge&code_challenge_method=S256";
    const RESOURCE: &str = "resource=https%3A%2F%2Fapi.example%2Fmcp";

    #[test]
    fn each_kind_keeps_its_consent_parameter_order() {
        let resource = Some("https://api.example/mcp");
        assert_eq!(
            query(&WORKSPACE, Some("read"), resource, true),
            format!("{START}&state=state&audience=api&prompt=login&scope=read&{PKCE}")
        );
        assert_eq!(
            query(&PLUGIN, Some("read write"), resource, true),
            format!("{START}&state=state&{RESOURCE}&scope=read+write&{PKCE}")
        );
        assert_eq!(
            query(&PERSONAL, Some("read"), resource, true),
            format!("{START}&actor=user&scope=read&prompt=consent&state=state&{PKCE}")
        );
        assert_eq!(
            query(&NATIVE_MCP, Some("read"), resource, true),
            format!("{START}&state=state&{PKCE}&{RESOURCE}&scope=read")
        );
        // Whatever the request does not have is left out, never sent empty.
        assert_eq!(
            query(&PLUGIN, None, None, false),
            format!("{START}&state=state")
        );
    }

    #[test]
    fn each_kind_keeps_its_token_form_order() {
        let confidential = Client {
            id: "client",
            secret: Some("secret"),
            resource: Some("resource"),
        };
        let public = Client {
            id: "client",
            secret: None,
            resource: Some("resource"),
        };
        let code = Redeem::Code {
            code: "code",
            redirect_uri: "redirect",
            verifier: Some("verifier"),
        };
        let names = |form: Vec<(&str, &str)>| {
            form.into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
                .join(",")
        };
        assert_eq!(
            WORKSPACE.token_form(&confidential, &code),
            [
                ("client_id", "client"),
                ("client_secret", "secret"),
                ("grant_type", "authorization_code"),
                ("code", "code"),
                ("redirect_uri", "redirect"),
                ("code_verifier", "verifier"),
            ]
        );
        assert_eq!(
            names(PLUGIN.token_form(&confidential, &code)),
            "grant_type,code,redirect_uri,client_id,client_secret,resource,code_verifier"
        );
        assert_eq!(
            names(PERSONAL.token_form(&public, &code)),
            "grant_type,client_id,redirect_uri,code,code_verifier"
        );
        assert_eq!(
            names(NATIVE_MCP.token_form(&public, &code)),
            "grant_type,code,client_id,redirect_uri,code_verifier,resource"
        );
        let refresh = Redeem::Refresh("old");
        assert_eq!(
            WORKSPACE.token_form(&confidential, &refresh),
            [
                ("client_id", "client"),
                ("client_secret", "secret"),
                ("grant_type", "refresh_token"),
                ("refresh_token", "old"),
            ]
        );
        assert_eq!(
            names(PLUGIN.token_form(&public, &refresh)),
            "grant_type,refresh_token,client_id,resource"
        );
        // A public client never sends a secret and no kind sends a missing verifier.
        let bare = Redeem::Code {
            code: "code",
            redirect_uri: "redirect",
            verifier: None,
        };
        for (name, kind) in KINDS {
            let form = names(kind.token_form(&public, &bare));
            assert!(
                !form.contains("client_secret") && !form.contains("code_verifier"),
                "{name}"
            );
        }
        assert!(PERSONAL.token_form(&public, &refresh).is_empty());
        assert!(NATIVE_MCP.token_form(&public, &refresh).is_empty());
    }

    #[test]
    fn states_and_codes_follow_each_kinds_rule() {
        let nonce = nonce();
        assert_eq!(nonce.len(), 43);
        for (name, kind) in KINDS {
            assert!(kind.state.accepts(&kind.state.mint()), "{name}");
            assert!(kind.accepts_code("code"), "{name}");
            assert!(kind.accepts_code(&"c".repeat(4096)), "{name}");
            assert!(!kind.accepts_code(""), "{name}");
            assert!(!kind.accepts_code(&"c".repeat(4097)), "{name}");
            assert_eq!(kind.accepts_code("two words"), !kind.graphic_code, "{name}");
        }
        assert_eq!(WORKSPACE.state.mint().len(), 36);
        assert!(PLUGIN.state.accepts(&format!("{nonce}.{}", "d".repeat(64))));
        assert!(!PLUGIN.state.accepts(""));
        assert!(!PLUGIN.state.accepts(&"s".repeat(129)));
        for kind in [&PERSONAL, &NATIVE_MCP] {
            assert!(!kind.state.accepts(&nonce[1..]));
            assert!(!kind.state.accepts(&format!("{nonce}x")));
        }
        assert!(PERSONAL.state.accepts(&"+".repeat(43)));
        assert!(!NATIVE_MCP.state.accepts(&"+".repeat(43)));
        let proof = Pkce::new();
        assert_eq!(proof.verifier.len(), 43);
        assert_eq!(
            proof.challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(proof.verifier.as_bytes()))
        );
        assert_ne!(Pkce::new().verifier, proof.verifier);
    }

    fn outcome(kind: &Kind, change: &dyn Fn(&mut Value)) -> Result<Tokens, Invalid> {
        let mut data = json!({"access_token":"access","refresh_token":"refresh",
            "expires_in":3600,"token_type":"Bearer","scope":"read"});
        change(&mut data);
        kind.tokens(&data)
    }

    fn without(name: &'static str) -> impl Fn(&mut Value) {
        move |data| drop(data.as_object_mut().unwrap().remove(name))
    }

    fn with(name: &'static str, value: Value) -> impl Fn(&mut Value) {
        move |data| data[name] = value.clone()
    }

    #[test]
    fn token_responses_follow_each_kinds_rule() {
        let refused = |kind: &Kind, change: &dyn Fn(&mut Value)| outcome(kind, change).err();
        for (name, kind) in KINDS {
            assert!(outcome(kind, &|_| {}).is_ok(), "{name}");
            for bad in [json!(""), json!("two words"), json!(7), json!(null)] {
                assert_eq!(
                    refused(kind, &with("access_token", bad)),
                    Some(Invalid::AccessToken),
                    "{name}"
                );
            }
            assert_eq!(
                refused(kind, &without("access_token")),
                Some(Invalid::AccessToken),
                "{name}"
            );
            for bad in [json!("3600"), json!(3600.5), json!(0), json!(i64::MAX)] {
                assert_eq!(
                    refused(kind, &with("expires_in", bad)),
                    Some(Invalid::Lifetime),
                    "{name}"
                );
            }
        }
        // Lifetime: only the plugin kind accepts a token that never expires.
        for (kind, required, least) in [
            (&WORKSPACE, true, 121),
            (&PLUGIN, false, 121),
            (&PERSONAL, true, 61),
            (&NATIVE_MCP, true, 1),
        ] {
            assert_eq!(outcome(kind, &without("expires_in")).is_err(), required);
            assert_eq!(
                outcome(kind, &with("expires_in", json!(null))).is_err(),
                required
            );
            assert!(outcome(kind, &with("expires_in", json!(least))).is_ok());
            assert!(outcome(kind, &with("expires_in", json!(least - 1))).is_err());
        }
        let now = chrono::Utc::now().timestamp();
        let expires = outcome(&WORKSPACE, &|_| {}).unwrap().expires.unwrap();
        assert!((now + 3600..=now + 3602).contains(&expires));
        assert!(
            outcome(&PLUGIN, &without("expires_in"))
                .unwrap()
                .expires
                .is_none()
        );
        // Refresh token: required, kept when usable, or never read.
        for (kind, required) in [(&WORKSPACE, true), (&PERSONAL, true)] {
            for change in [
                &without("refresh_token") as &dyn Fn(&mut Value),
                &with("refresh_token", json!("two words")),
                &with("refresh_token", json!(7)),
            ] {
                assert_eq!(
                    refused(kind, change),
                    required.then_some(Invalid::RefreshToken)
                );
            }
        }
        for unusable in [json!("two words"), json!(""), json!(7), json!(null)] {
            let tokens = outcome(&PLUGIN, &with("refresh_token", unusable.clone())).unwrap();
            assert!(tokens.refresh.is_none());
            let tokens = outcome(&NATIVE_MCP, &with("refresh_token", unusable)).unwrap();
            assert!(tokens.refresh.is_none());
        }
        let kept = |kind: &Kind| outcome(kind, &|_| {}).unwrap().refresh;
        assert_eq!(kept(&WORKSPACE).unwrap().as_str(), "refresh");
        assert_eq!(kept(&PLUGIN).unwrap().as_str(), "refresh");
        assert!(kept(&NATIVE_MCP).is_none());
        // Token text: length and alphabet.
        let long = json!("a".repeat(4097));
        assert!(outcome(&WORKSPACE, &with("access_token", long.clone())).is_ok());
        assert!(outcome(&PLUGIN, &with("access_token", long.clone())).is_err());
        assert!(outcome(&PERSONAL, &with("access_token", long.clone())).is_err());
        assert!(outcome(&NATIVE_MCP, &with("access_token", long)).is_ok());
        let longest = json!("a".repeat(8001));
        assert!(outcome(&NATIVE_MCP, &with("access_token", longest)).is_err());
        let symbols = json!("semi;colon");
        assert!(outcome(&PLUGIN, &with("access_token", symbols.clone())).is_ok());
        assert!(outcome(&NATIVE_MCP, &with("access_token", symbols)).is_err());
        assert!(outcome(&NATIVE_MCP, &with("access_token", json!("padded=="))).is_ok());
        assert!(outcome(&NATIVE_MCP, &with("access_token", json!("=padded"))).is_err());
        assert!(outcome(&NATIVE_MCP, &with("access_token", json!("pad=ded"))).is_err());
        // Token type and scope are read only by the personal and native kinds.
        for (kind, checked) in [
            (&WORKSPACE, false),
            (&PLUGIN, false),
            (&PERSONAL, true),
            (&NATIVE_MCP, true),
        ] {
            for change in [
                &with("token_type", json!("mac")) as &dyn Fn(&mut Value),
                &without("token_type"),
            ] {
                assert_eq!(refused(kind, change), checked.then_some(Invalid::TokenType));
            }
            assert!(outcome(kind, &with("token_type", json!("bearer"))).is_ok());
            assert_eq!(
                refused(kind, &with("scope", json!(["read"]))),
                checked.then_some(Invalid::Scope)
            );
        }
        assert_eq!(refused(&PERSONAL, &without("scope")), Some(Invalid::Scope));
        assert!(outcome(&NATIVE_MCP, &without("scope")).is_ok());
        assert!(outcome(&NATIVE_MCP, &with("scope", json!(null))).is_ok());
        let wide = json!("s".repeat(2049));
        assert!(outcome(&PERSONAL, &with("scope", wide.clone())).is_ok());
        assert_eq!(
            refused(&NATIVE_MCP, &with("scope", wide)),
            Some(Invalid::Scope)
        );
        // The first failed check names the refusal.
        let nothing = Presented {
            token_type: None,
            access: "",
            refresh: None,
            expires_in: None,
            scope: None,
        };
        assert_eq!(PERSONAL.token.admits(&nothing), Err(Invalid::TokenType));
        assert_eq!(WORKSPACE.token.admits(&nothing), Err(Invalid::Lifetime));
        assert_eq!(PLUGIN.token.admits(&nothing), Err(Invalid::AccessToken));
    }

    #[test]
    fn requested_scopes_refuse_a_write_without_a_write_scope() {
        let read = vec!["read".to_owned()];
        let write = vec!["write".to_owned(), "admin".to_owned()];
        let scope = |write: &[String], writes, scopeless, separator| {
            requested_scope(&read, write, writes, scopeless, separator).ok()
        };
        assert_eq!(scope(&write, false, false, ","), Some(Some("read".into())));
        assert_eq!(
            scope(&write, true, false, " "),
            Some(Some("read write admin".into()))
        );
        assert_eq!(scope(&[], true, false, ","), None);
        assert_eq!(scope(&[], true, true, ","), Some(Some("read".into())));
        assert!(matches!(
            requested_scope(&[], &[], false, false, ","),
            Ok(None)
        ));
        assert!(matches!(
            requested_scope(&[], &[], true, true, ","),
            Ok(None)
        ));
    }

    #[test]
    fn rejected_refreshes_and_freshness() {
        assert!(refresh_rejected(&json!({"error":"invalid_grant"})));
        assert!(refresh_rejected(&json!({"error":"bad_refresh_token"})));
        assert!(!refresh_rejected(&json!({"error":"server_error"})));
        assert!(!refresh_rejected(&json!({"error":["invalid_grant"]})));
        assert!(!refresh_rejected(&json!({})));
        assert!(fresh(i64::MAX));
        assert!(!fresh(chrono::Utc::now().timestamp() + MARGIN));
        assert!(fresh(chrono::Utc::now().timestamp() + MARGIN + 5));
    }
}
