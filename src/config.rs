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

#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Consolidation {
    pub enabled: bool, pub change_threshold: i64, pub interval_secs: i64,
    pub max_files: usize, pub budget_micros: u64, pub timeout_secs: u64,
}
#[rustfmt::skip]
impl Default for Consolidation {
    fn default() -> Self { Self { enabled: true, change_threshold: 2, interval_secs: 86_400, max_files: 8, budget_micros: 1_900, timeout_secs: 8 } }
}
#[rustfmt::skip]
impl Consolidation {
    fn from_env() -> Result<Self> {
        let default = Self::default();
        let number = |name: &str, min: u64, max: u64, fallback: u64| -> Result<u64> {
            let Some(raw) = env::var_os(name) else { return Ok(fallback); };
            raw.to_str().and_then(|s| s.parse::<u64>().ok()).filter(|n| (min..=max).contains(n))
                .with_context(|| format!("{name} must be an integer from {min} to {max}"))
        };
        Ok(Self {
            enabled: match env::var("HOOT_CONSOLIDATION_ENABLED").as_deref() {
                Ok("0" | "false") => false, Ok("1" | "true") | Err(_) => true,
                Ok(_) => anyhow::bail!("HOOT_CONSOLIDATION_ENABLED must be true or false"),
            },
            change_threshold: number("HOOT_CONSOLIDATION_THRESHOLD", 1, 1000, default.change_threshold as u64)? as i64,
            interval_secs: number("HOOT_CONSOLIDATION_INTERVAL_SECS", 1, 2_592_000, default.interval_secs as u64)? as i64,
            max_files: number("HOOT_CONSOLIDATION_MAX_FILES", 2, 8, default.max_files as u64)? as usize,
            budget_micros: number("HOOT_CONSOLIDATION_BUDGET_MICROS", 0, 1_900, default.budget_micros)?,
            timeout_secs: number("HOOT_CONSOLIDATION_TIMEOUT_SECS", 1, 60, default.timeout_secs)?,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Semantic {
    pub enabled: bool,
    pub model: String,
    pub dimensions: usize,
    pub timeout_ms: u64,
    pub backfill_limit: usize,
}
impl Default for Semantic {
    fn default() -> Self {
        Self {
            enabled: false,
            model: "openai/text-embedding-3-small".into(),
            dimensions: 1536,
            timeout_ms: 750,
            backfill_limit: 8,
        }
    }
}
impl Semantic {
    fn from_env() -> Result<Self> {
        let default = Self::default();
        let enabled = match env::var("HOOT_SEMANTIC_ENABLED").as_deref() {
            Ok("1" | "true") => true,
            Ok("0" | "false") | Err(_) => false,
            Ok(_) => anyhow::bail!("HOOT_SEMANTIC_ENABLED must be true or false"),
        };
        let number = |name: &str, min: u64, max: u64, fallback: usize| -> Result<usize> {
            let Some(raw) = env::var_os(name) else {
                return Ok(fallback);
            };
            raw.to_str()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| (min..=max).contains(n))
                .map(|n| n as usize)
                .with_context(|| format!("{name} must be an integer from {min} to {max}"))
        };
        let model = match env::var("HOOT_EMBEDDING_MODEL") {
            Ok(value) if crate::providers::openrouter::valid_model(&value) => value,
            Ok(_) => anyhow::bail!("Invalid HOOT_EMBEDDING_MODEL"),
            Err(_) => default.model,
        };
        Ok(Self {
            enabled,
            model,
            dimensions: number("HOOT_EMBEDDING_DIMENSIONS", 1, 16000, default.dimensions)?,
            timeout_ms: number(
                "HOOT_SEMANTIC_TIMEOUT_MS",
                1,
                5000,
                default.timeout_ms as usize,
            )? as u64,
            backfill_limit: number(
                "HOOT_SEMANTIC_BACKFILL_LIMIT",
                0,
                64,
                default.backfill_limit,
            )?,
        })
    }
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
    pub threads: Threads,
    pub notes: crate::notes::Quotas,
    pub consolidation: Consolidation,
    pub semantic: Semantic,
    pub limits: crate::limits::Policy,
    pub team_id: String,
    pub app_id: String,
    pub bot_user_id: String,
    pub generation: i64,
    pub transport: SlackTransport,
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
            threads: Threads::parse(|name| env::var_os(name))?,
            notes: crate::notes::Quotas::from_env()?,
            consolidation: Consolidation::from_env()?,
            semantic: Semantic::from_env()?,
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
            github_app: GithubApp::from_env()?,
            mcp_reads: crate::broker::mcp::reads::policy(
                &env::var("HOOT_MCP_READS").unwrap_or_else(|_| "{}".into()),
            )?,
            mcp_status: crate::worker::resume::Status::from_env()?,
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
