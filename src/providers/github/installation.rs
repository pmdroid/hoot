//! GitHub App auth. Only signed JWTs and short-lived installation tokens leave Hoot.
use super::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use zeroize::Zeroizing;

fn sign(app_id: &str, pem: &str) -> Result<Zeroizing<String>> {
    ensure!(
        app_id
            .parse::<u64>()
            .is_ok_and(|n| n > 0 && n.to_string() == app_id),
        "invalid app ID"
    );
    let now = chrono::Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &Header::new(Algorithm::RS256),
        &json!({"iss":app_id,"iat":now-60,"exp":now+540}),
        &EncodingKey::from_rsa_pem(pem.as_bytes())?,
    )?;
    Ok(Zeroizing::new(format!("Bearer {token}")))
}

pub(crate) fn validate_config(id: &str, pem: &str) -> Result<()> {
    ensure!(pem.len() <= 8192, "invalid app key");
    sign(id, pem).map(|_| ())
}

pub(crate) async fn prepare(
    provider: &dyn crate::Providers,
    login: &str,
    id: &str,
    pem: &str,
) -> Result<Zeroizing<String>> {
    ensure!(owner(login) && pem.len() <= 8192, "invalid installation");
    let jwt = sign(id, pem)?;
    let install = provider.github_installation(&jwt, login).await?;
    Ok(Zeroizing::new(format!("app:{id}:{install}:{pem}")))
}

fn parse(key: &str) -> Result<(u64, Zeroizing<String>)> {
    let mut parts = key.splitn(4, ':');
    ensure!(parts.next() == Some("app"), "unknown GitHub credential");
    let id = parts.next().context("missing app")?;
    let install = parts
        .next()
        .context("missing installation")?
        .parse::<u64>()?;
    ensure!(install > 0, "invalid installation");
    Ok((install, sign(id, parts.next().context("missing key")?)?))
}

pub(crate) fn validate(key: &str) -> Result<()> {
    parse(key).map(|_| ())
}

pub(crate) async fn find(client: &Client, jwt: &str, login: &str) -> Result<u64> {
    ensure!(owner(login), "invalid owner");
    let rows = get(
        client,
        jwt,
        "app_installations",
        "app/installations",
        &[("per_page", "100")],
    )
    .await?;
    rows.as_array()
        .context("missing installations")?
        .iter()
        .find(|row| {
            row["suspended_at"].is_null()
                && row["account"]["login"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(login))
        })
        .and_then(|row| row["id"].as_u64())
        .filter(|id| *id > 0)
        .context("installation unavailable")
}

pub(super) async fn authorize(
    client: &Client,
    key: &str,
    login: &str,
) -> Result<(Zeroizing<String>, Option<u64>)> {
    if !key.starts_with("app:") {
        ensure!(key.starts_with("Bearer "), "invalid GitHub authorization");
        return Ok((
            Zeroizing::new(key.into()),
            Some(super::installation(client, key, login).await?),
        ));
    }
    let (id, jwt) = parse(key)?;
    let url = format!("{}/app/installations/{id}/access_tokens", endpoint(client));
    let req=client.http.post(url).header("Authorization",jwt.as_str())
        .header("Accept","application/vnd.github+json")
        .header("X-GitHub-Api-Version","2022-11-28")
        .json(&json!({"permissions":{"contents":"read","issues":"read","pull_requests":"read","checks":"read"}}));
    let data = logged("github", "installation_token", req, Ok).await?;
    let token = data["token"]
        .as_str()
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
        .context("missing installation token")?;
    Ok((Zeroizing::new(format!("Bearer {token}")), None))
}
