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

#[derive(Clone, Copy)]
pub struct Threads {
    pub(crate) days: i32,
    pub(crate) turns: i64,
}

impl Default for Threads {
    fn default() -> Self {
        Self { days: 1, turns: 12 }
    }
}

impl Threads {
    fn parse(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Result<Self> {
        let number = |name: &str, min, max, fallback| -> Result<i32> {
            let Some(raw) = get(name) else {
                return Ok(fallback);
            };
            raw.to_str()
                .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
                .filter(|n| (min..=max).contains(n))
                .with_context(|| format!("{name} must be an integer from {min} to {max}"))
        };
        let defaults = Self::default();
        Ok(Self {
            days: number("HOOT_THREAD_RETENTION_DAYS", 0, 3650, defaults.days)?,
            turns: number("HOOT_THREAD_TURNS", 1, 50, defaults.turns as i32)?.into(),
        })
    }
}

/// Days an audit row is kept when `HOOT_AUDIT_RETENTION_DAYS` is not set.
pub(crate) const AUDIT_DAYS: i32 = 180;

/// Days an audit row is kept. Zero keeps every row.
fn audit_days(raw: Option<std::ffi::OsString>) -> Result<i32> {
    let Some(raw) = raw else {
        return Ok(AUDIT_DAYS);
    };
    raw.to_str()
        .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .filter(|days| *days == 0 || (30..=3650).contains(days))
        .context("HOOT_AUDIT_RETENTION_DAYS must be 0 or an integer from 30 to 3650")
}

pub enum SlackTransport {
    Socket(String),
    Http(String),
}

impl SlackTransport {
    fn parse(
        mode: Option<std::ffi::OsString>,
        secret: impl Fn(&str) -> Result<String>,
    ) -> Result<Self> {
        match mode.as_deref().map(std::ffi::OsStr::to_str) {
            None | Some(Some("socket")) => Ok(Self::Socket(secret("SLACK_APP_TOKEN")?)),
            Some(Some("http")) => Ok(Self::Http(secret("SLACK_SIGNING_SECRET")?)),
            _ => Err(anyhow!("SLACK_TRANSPORT must be socket or http")),
        }
    }
}

#[test]
fn slack_transport_requires_only_its_own_secret() {
    for mode in [None, Some("socket"), Some("http")] {
        let http = mode == Some("http");
        let value = mode.map(std::ffi::OsString::from);
        let transport = SlackTransport::parse(value.clone(), |name| {
            assert_eq!(
                name,
                if http {
                    "SLACK_SIGNING_SECRET"
                } else {
                    "SLACK_APP_TOKEN"
                }
            );
            Ok("test".into())
        })
        .unwrap();
        assert_eq!(matches!(transport, SlackTransport::Http(_)), http);
        assert!(SlackTransport::parse(value, |_| Err(anyhow!("missing"))).is_err());
    }
    assert!(SlackTransport::parse(Some("both".into()), |_| unreachable!()).is_err());
}

pub struct Config {
    pub(crate) mcp_reads: crate::broker::mcp::reads::Policy,
    pub(crate) mcp_status: Option<crate::worker::resume::Status>,
    /// Public keys trusted to sign plugin archives, by publisher.
    pub(crate) plugin_signatures: crate::registry::signature::Policy,
    pub threads: Threads,
    pub(crate) audit_days: i32,
    pub limits: crate::limits::Policy,
    pub(crate) review_model: Option<String>,
    pub team_id: String,
    pub app_id: String,
    pub bot_user_id: String,
    pub generation: i64,
    pub transport: SlackTransport,
    pub bot_token: String,
    pub client_id: String,
    pub linear_client: Option<(String, String)>,
    pub(crate) personal_oauth: Option<crate::settings::PersonalOAuthConfig>,
    pub github_app: Option<GithubApp>,
    pub github_client: Option<(String, String)>,
    pub client_secret: String,
    pub public_url: String,
    pub key_id: String,
    pub key: zeroize::Zeroizing<[u8; 32]>,
    /// Keys kept only to open older values and to derive lookup identifiers.
    pub older_keys: crate::keyring::OlderKeys,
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
            "Provide MIGRATION_DATABASE_URL only to hoot migrate and hoot rekey"
        );
        Self::load(database_url)
    }

    /// The service configuration for `hoot rekey`, which rewrites sealed rows
    /// as the migration role so the runtime role needs no wider grants.
    pub fn for_rekey() -> Result<Self> {
        Self::load(required("MIGRATION_DATABASE_URL")?)
    }

    fn load(database_url: String) -> Result<Self> {
        let generation = required("SLACK_INSTALLATION_GENERATION")?.parse()?;
        ensure!(
            generation > 0,
            "SLACK_INSTALLATION_GENERATION must be positive"
        );
        let key: zeroize::Zeroizing<[u8; 32]> = STANDARD
            .decode(zeroize::Zeroizing::new(required("HOOT_ENCRYPTION_KEY")?).as_str())
            .ok()
            .map(zeroize::Zeroizing::new)
            .and_then(|b| b.as_slice().try_into().ok())
            .map(zeroize::Zeroizing::new)
            .ok_or_else(|| anyhow!("HOOT_ENCRYPTION_KEY must be 32 bytes in standard Base64"))?;
        let key_id = required("HOOT_ENCRYPTION_KEY_ID")?;
        let older_keys = crate::keyring::OlderKeys::from_env(&key_id, &key)?;
        Ok(Self {
            threads: Threads::parse(|name| env::var_os(name))?,
            audit_days: audit_days(env::var_os("HOOT_AUDIT_RETENTION_DAYS"))?,
            limits: crate::limits::Policy::from_env()?,
            review_model: crate::review::parse_model(env::var_os("HOOT_REVIEW_MODEL"))?,
            database_url,
            generation,
            key,
            key_id,
            older_keys,
            public_url: origin(&required("HOOT_PUBLIC_URL")?)?,
            bind: env::var("HOOT_BIND")
                .unwrap_or_else(|_| "127.0.0.1:3000".into())
                .parse()
                .context("Invalid HOOT_BIND")?,
            team_id: required("SLACK_TEAM_ID")?,
            app_id: required("SLACK_APP_ID")?,
            bot_user_id: required("SLACK_BOT_USER_ID")?,
            transport: SlackTransport::parse(env::var_os("SLACK_TRANSPORT"), required)?,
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
            personal_oauth: crate::settings::PersonalOAuthConfig::from_env()?,
            github_app: GithubApp::from_env()?,
            mcp_reads: crate::broker::mcp::reads::policy(
                &env::var("HOOT_MCP_READS").unwrap_or_else(|_| "{}".into()),
            )?,
            mcp_status: crate::worker::resume::Status::from_env()?,
            plugin_signatures: crate::registry::signature::parse(
                &env::var("HOOT_PLUGIN_SIGNATURES").unwrap_or_else(|_| "{}".into()),
            )
            .context("Invalid HOOT_PLUGIN_SIGNATURES")?,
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
    fn storage_days_and_prompt_turns_are_independent() {
        let defaults = Threads::parse(|_| None).unwrap();
        assert_eq!((defaults.days, defaults.turns), (1, 12));
        let parse = |days: &str, turns: &str| {
            Threads::parse(|key| {
                Some(
                    if key == "HOOT_THREAD_TURNS" {
                        turns
                    } else {
                        days
                    }
                    .into(),
                )
            })
        };
        assert_eq!(parse("0", "50").unwrap().days, 0);
        assert_eq!(parse("90", "50").unwrap().turns, 50);
        for bad in [
            "",
            " 1",
            "-1",
            "+1",
            "1.5",
            "forever",
            "3651",
            "99999999999999999",
        ] {
            assert!(parse(bad, "1").is_err());
            assert!(parse("1", bad).is_err());
        }
        assert!(parse("1", "0").is_err());
        assert!(parse("1", "51").is_err());
    }
    #[test]
    fn audit_retention_defaults_to_180_days_and_zero_keeps_everything() {
        assert_eq!(audit_days(None).unwrap(), 180);
        for (raw, days) in [("0", 0), ("30", 30), ("365", 365), ("3650", 3650)] {
            assert_eq!(audit_days(Some(raw.into())).unwrap(), days);
        }
        for bad in ["", " 90", "-1", "+90", "1", "29", "3651", "90.5", "forever"] {
            assert!(audit_days(Some(bad.into())).is_err(), "{bad:?}");
        }
    }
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
