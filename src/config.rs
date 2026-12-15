use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{env, net::SocketAddr};
use url::Url;

// Never derive Debug: tokens, the database URL and the encryption key are secrets.
pub struct GithubApp {
    pub slug: String,
    pub id: String,
    pub owner: String,
    pub pem: zeroize::Zeroizing<String>,
}

impl GithubApp {
    fn from_env() -> Result<Option<Self>> {
        if ![
            "GITHUB_APP_ID",
            "GITHUB_APP_OWNER",
            "GITHUB_APP_PRIVATE_KEY_FILE",
        ]
        .iter()
        .any(|key| env::var_os(key).is_some())
        {
            return Ok(None);
        }
        let slug = required("GITHUB_APP_SLUG")?;
        let id = required("GITHUB_APP_ID")?;
        let owner = required("GITHUB_APP_OWNER")?;
        ensure!(
            slug.len() <= 100 && slug.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "Invalid GITHUB_APP_SLUG"
        );
        ensure!(
            crate::broker::connection::valid_resource("github", &owner),
            "Invalid GITHUB_APP_OWNER"
        );
        let pem = zeroize::Zeroizing::new(
            std::fs::read_to_string(required("GITHUB_APP_PRIVATE_KEY_FILE")?)
                .context("Cannot read GitHub App private key")?,
        );
        crate::broker::connection::validate_config(&id, &pem)
            .context("Invalid GitHub App ID or private key")?;
        Ok(Some(Self {
            slug,
            id,
            owner,
            pem,
        }))
    }
}

pub struct Config {
    pub limits: crate::limits::Policy,
    pub team_id: String,
    pub app_id: String,
    pub bot_user_id: String,
    pub generation: i64,
    pub app_token: String,
    pub bot_token: String,
    pub client_id: String,
    pub linear_client: Option<(String, String)>,
    pub github_app: Option<GithubApp>,
    pub github_client: Option<(String, String)>,
    pub client_secret: String,
    pub public_url: String,
    pub key_id: String,
    pub key: [u8; 32],
    pub database_url: String,
    pub bind: SocketAddr,
}
pub fn required(name: &str) -> Result<String> {
    env::var(name)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("Missing {name}"))
}
fn origin(value: &str) -> Result<String> {
    let url = Url::parse(value).context("Invalid HOOT_PUBLIC_URL")?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "HOOT_PUBLIC_URL must be an HTTPS origin without credentials, path, query or fragment"
    );
    Ok(url.origin().ascii_serialization())
}
impl Config {
    pub fn from_env() -> Result<Self> {
        let database_url = required("DATABASE_URL")?;
        ensure!(
            env::var_os("MIGRATION_DATABASE_URL").is_none(),
            "Provide MIGRATION_DATABASE_URL only to hoot migrate"
        );
        let generation = required("SLACK_INSTALLATION_GENERATION")?.parse()?;
        ensure!(
            generation > 0,
            "SLACK_INSTALLATION_GENERATION must be positive"
        );
        let key = STANDARD
            .decode(required("HOOT_ENCRYPTION_KEY")?)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| anyhow!("HOOT_ENCRYPTION_KEY must be 32 bytes in standard Base64"))?;
        Ok(Self {
            limits: crate::limits::Policy::from_env()?,
            database_url,
            generation,
            key,
            key_id: required("HOOT_ENCRYPTION_KEY_ID")?,
            public_url: origin(&required("HOOT_PUBLIC_URL")?)?,
            bind: env::var("HOOT_BIND")
                .unwrap_or_else(|_| "127.0.0.1:3000".into())
                .parse()
                .context("Invalid HOOT_BIND")?,
            team_id: required("SLACK_TEAM_ID")?,
            app_id: required("SLACK_APP_ID")?,
            bot_user_id: required("SLACK_BOT_USER_ID")?,
            app_token: required("SLACK_APP_TOKEN")?,
            bot_token: required("SLACK_BOT_TOKEN")?,
            client_id: required("SLACK_OIDC_CLIENT_ID")?,
            linear_client: match (
                env::var_os("LINEAR_CLIENT_ID"),
                env::var_os("LINEAR_CLIENT_SECRET"),
            ) {
                (None, None) => None,
                _ => Some((
                    required("LINEAR_CLIENT_ID")?,
                    required("LINEAR_CLIENT_SECRET")?,
                )),
            },
            github_app: GithubApp::from_env()?,
            github_client: match (
                env::var_os("GITHUB_CLIENT_ID"),
                env::var_os("GITHUB_CLIENT_SECRET"),
            ) {
                (None, None) => None,
                _ => Some((
                    required("GITHUB_CLIENT_ID")?,
                    required("GITHUB_CLIENT_SECRET")?,
                )),
            },
            client_secret: required("SLACK_OIDC_CLIENT_SECRET")?,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_https_origins_only() {
        assert_eq!(
            origin("https://Hoot.Example:443/").unwrap(),
            "https://hoot.example"
        );
        for value in [
            "http://x",
            "https://user:x@hoot.example",
            "https://x/path",
            "https://x?query",
            "https://x#fragment",
        ] {
            assert!(origin(value).is_err());
        }
    }
}
