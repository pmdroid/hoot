//! Host-side credential placement. Values come from the encrypted store and go
//! only into request headers. Nothing here is returned to plugin code.
use anyhow::{Context, Result, ensure};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    Broker,
    manifest::{Access, Credential, Declaration},
    store::Fields,
};

type Headers = Vec<(String, Zeroizing<String>)>;

pub(super) fn text<'a>(fields: &'a Fields, name: &str) -> Result<&'a str> {
    let value = std::str::from_utf8(fields.get(name).context("missing credential field")?)?;
    ensure!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic()),
        "invalid credential field"
    );
    Ok(value)
}

pub(super) fn api_headers(d: &Declaration, fields: &Fields) -> Result<Headers> {
    api_headers_with(d, fields, None)
}

fn api_headers_with(d: &Declaration, fields: &Fields, prefix: Option<&str>) -> Result<Headers> {
    let Credential::ApiKey { headers, .. } = &d.credential else {
        anyhow::bail!("unexpected credentials")
    };
    headers
        .iter()
        .map(|h| {
            let mut value = Zeroizing::new(prefix.unwrap_or(&h.prefix).to_owned());
            value.push_str(text(fields, &h.field)?);
            Ok((h.name.clone(), value))
        })
        .collect()
}

#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "broker tests check credential placement through this wrapper"
    )
)]
pub(super) async fn headers(
    broker: &Broker,
    declaration: &Declaration,
    connection: &str,
    access: Access,
    target: &url::Url,
) -> Result<Headers> {
    headers_for(broker, declaration, connection, access, target, "").await
}

pub(super) async fn headers_for(
    broker: &Broker,
    declaration: &Declaration,
    connection: &str,
    access: Access,
    target: &url::Url,
    operation: &str,
) -> Result<Headers> {
    let plugin = declaration.plugin.as_str();
    match &declaration.credential {
        Credential::OriginOnly { .. } => anyhow::bail!("origin-only access has no operations"),
        Credential::HostAuthorization { .. } => anyhow::bail!("requires host connection"),
        Credential::ApiKey { .. } => {
            let stored;
            let fields = if let Some((id, fields)) = &broker.legacy {
                ensure!(
                    id == plugin && connection == super::SHARED && access == Access::Read,
                    "wrong credential scope"
                );
                fields
            } else {
                stored = broker
                    .store()?
                    .fields(plugin, connection)
                    .await?
                    .context("credential is not configured")?;
                &stored
            };
            let prefix = declaration
                .operations
                .get(operation)
                .and_then(|op| op.credential_prefix.as_deref());
            api_headers_with(declaration, fields, prefix)
        }
        Credential::Oauth2 { .. } => {
            let header =
                super::oauth::authorization(broker, declaration, connection, access, target)
                    .await?;
            Ok(vec![("Authorization".into(), header)])
        }
        Credential::PrivateKey { .. } => {
            let fields = broker
                .store()?
                .fields(plugin, connection)
                .await?
                .context("credential is not configured")?;
            setup_headers(broker, declaration, &fields).await
        }
    }
}

pub(super) async fn setup_headers(
    broker: &Broker,
    declaration: &Declaration,
    fields: &Fields,
) -> Result<Headers> {
    match &declaration.credential {
        Credential::PrivateKey {
            lifetime_seconds,
            exchange,
            ..
        } => {
            let jwt = sign(fields, *lifetime_seconds)?;
            let Some(exchange) = exchange else {
                return Ok(vec![("Authorization".into(), bearer(&jwt))]);
            };
            let url = super::fill(&exchange.origin, &exchange.route, |name| {
                text(fields, name).ok().map(str::to_owned)
            })?;
            ensure!(
                declaration.origins.contains(&exchange.origin)
                    && url.origin().ascii_serialization() == exchange.origin,
                "unapproved destination"
            );
            let data = broker.token(url.as_str(), &[], Some(&bearer(&jwt))).await?;
            let token = data[&exchange.token_field]
                .as_str()
                .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
                .context("missing exchanged token")?;
            Ok(vec![("Authorization".into(), bearer(token))])
        }
        _ => api_headers(declaration, fields),
    }
}

fn bearer(token: &str) -> Zeroizing<String> {
    let mut value = Zeroizing::new("Bearer ".to_owned());
    value.push_str(token);
    value
}

/// Sign a short-lived RS256 JWT with the stored private key.
pub(super) fn sign(fields: &Fields, lifetime: i64) -> Result<Zeroizing<String>> {
    let issuer = text(fields, "issuer")?;
    ensure!(issuer.len() <= 256, "invalid issuer");
    let pem = fields.get("private_key").context("missing private key")?;
    ensure!(pem.len() <= 8192, "invalid private key");
    let key = EncodingKey::from_rsa_pem(pem).map_err(|_| anyhow::anyhow!("invalid private key"))?;
    let now = chrono::Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &Header::new(Algorithm::RS256),
        &json!({"iss": issuer, "iat": now - 60, "exp": now + lifetime}),
        &key,
    )
    .map_err(|_| anyhow::anyhow!("signing failed"))?;
    Ok(Zeroizing::new(token))
}
