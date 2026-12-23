//! `hoot init`: an interactive first-run setup in the terminal.
//!
//! It asks for the public HTTPS address and the database, applies the
//! migrations with that one role, generates the encryption key, prints a
//! Slack link that creates the app from a ready manifest, reads the four
//! Slack credentials, looks up the workspace, bot and app IDs with them and
//! writes an environment file that `hoot check` and `hoot serve` can use.
//! Nothing is sent anywhere except Slack's `auth.test` and `bots.info` and
//! the database the operator names.
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::RngCore;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SLACK_API: &str = "https://slack.com/api";
const DEFAULT_OUT: &str = "hoot.env";
const DEFAULT_DATABASE: &str = "postgresql://hoot@localhost/hoot";

/// Bot scopes in the generated manifest: the six that docs/slack.md lists as
/// required, plus `im:write` for durable approval cards in direct messages.
pub const BOT_SCOPES: [&str; 7] = [
    "app_mentions:read",
    "channels:history",
    "channels:read",
    "users:read",
    "chat:write",
    "reactions:write",
    "im:write",
];
pub const BOT_EVENTS: [&str; 4] = [
    "app_mention",
    "message.channels",
    "member_joined_channel",
    "member_left_channel",
];

/// Options from the command line: `hoot init [--out PATH] [--force]`.
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub out: PathBuf,
    pub force: bool,
}

impl Options {
    pub fn parse<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Result<Self> {
        let mut options = Self {
            out: PathBuf::from(DEFAULT_OUT),
            force: false,
        };
        let mut args = args.iter().map(AsRef::as_ref);
        while let Some(arg) = args.next() {
            if arg == "--force" {
                options.force = true;
            } else if arg == "--out" {
                let path = args.next().context("--out needs a file path")?;
                options.out = PathBuf::from(path);
            } else {
                bail!(
                    "Unsupported argument {:?}. Usage: hoot init [--out PATH] [--force]",
                    arg
                );
            }
        }
        Ok(options)
    }
}

/// The Slack app manifest for one Hoot installation, in Socket Mode.
pub fn manifest(public_url: &str) -> Value {
    json!({
        "display_information": {
            "name": "Hoot",
            "description": "Shared team investigations in Slack threads",
        },
        "features": {
            "bot_user": { "display_name": "Hoot", "always_online": true },
        },
        "oauth_config": {
            "redirect_urls": [format!("{public_url}/auth/slack/callback")],
            "scopes": { "bot": BOT_SCOPES },
        },
        "settings": {
            "event_subscriptions": { "bot_events": BOT_EVENTS },
            "interactivity": { "is_enabled": true },
            "org_deploy_enabled": false,
            "socket_mode_enabled": true,
            "token_rotation_enabled": false,
        },
    })
}

/// Slack's documented link that opens app creation with this manifest filled in.
pub fn manifest_link(manifest: &Value) -> String {
    let encoded: String =
        url::form_urlencoded::byte_serialize(manifest.to_string().as_bytes()).collect();
    format!("https://api.slack.com/apps?new_app=1&manifest_json={encoded}")
}

/// IDs that `auth.test` and `bots.info` report for the bot token.
#[derive(Debug, PartialEq, Eq)]
pub struct SlackIds {
    pub team: String,
    pub team_id: String,
    pub bot_user_id: String,
    pub bot_id: String,
    pub app_id: String,
}

fn id_like(value: &Value, prefixes: &str) -> Option<String> {
    let id = value.as_str()?;
    let ok = id.len() >= 2
        && id.len() <= 32
        && id.starts_with(|c| prefixes.contains(c))
        && id
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    ok.then(|| id.to_owned())
}

/// Read the workspace, bot user and bot from an `auth.test` answer.
pub fn parse_auth(data: &Value) -> Result<(String, String, String, String)> {
    ensure!(data["ok"] == true, "Slack did not accept the bot token");
    let team = data["team"].as_str().unwrap_or_default().to_owned();
    let team_id = id_like(&data["team_id"], "TE").context("auth.test returned no team ID")?;
    let user = id_like(&data["user_id"], "UW").context("auth.test returned no bot user ID")?;
    let bot = id_like(&data["bot_id"], "B")
        .context("This is not a bot token. Copy the Bot User OAuth Token (xoxb-)")?;
    Ok((team, team_id, user, bot))
}

/// Read the app that owns the bot from a `bots.info` answer.
pub fn parse_bot(data: &Value, bot_id: &str, bot_user_id: &str) -> Result<String> {
    ensure!(data["ok"] == true, "Slack did not return the bot");
    let bot = &data["bot"];
    ensure!(
        bot["id"] == bot_id && bot["user_id"] == bot_user_id && bot["deleted"] == false,
        "Slack returned a different or deleted bot"
    );
    id_like(&bot["app_id"], "A").context("bots.info returned no app ID")
}

async fn slack_ids(http: &reqwest::Client, bot_token: &str) -> Result<SlackIds> {
    let auth: Value = http
        .post(format!("{SLACK_API}/auth.test"))
        .bearer_auth(bot_token)
        .send()
        .await
        .context("Cannot reach slack.com")?
        .json()
        .await
        .context("Unexpected answer from Slack")?;
    let (team, team_id, bot_user_id, bot_id) = parse_auth(&auth)?;
    let info: Value = http
        .get(format!("{SLACK_API}/bots.info"))
        .query(&[("bot", bot_id.as_str())])
        .bearer_auth(bot_token)
        .send()
        .await
        .context("Cannot reach slack.com")?
        .json()
        .await
        .context("Unexpected answer from Slack")?;
    let app_id = parse_bot(&info, &bot_id, &bot_user_id)?;
    Ok(SlackIds {
        team,
        team_id,
        bot_user_id,
        bot_id,
        app_id,
    })
}

/// A fresh 32-byte encryption key in standard Base64.
pub fn new_key() -> String {
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(key.as_mut());
    STANDARD.encode(key.as_ref())
}

/// One `NAME='value'` line that both `set -a; . FILE` and systemd's
/// `EnvironmentFile=` read the same way. Single quotes and line breaks are
/// refused, because the two readers would disagree about them.
pub fn env_line(name: &str, value: &str) -> Result<String> {
    ensure!(
        !value.contains(['\'', '\n', '\r', '\0']),
        "{name} cannot contain a single quote or a line break"
    );
    Ok(format!("{name}='{value}'\n"))
}

/// Everything the wizard writes.
pub struct Answers {
    pub public_url: String,
    pub database_url: String,
    pub tls: Option<(String, String)>,
    pub bot_token: String,
    pub app_token: String,
    pub client_id: String,
    pub client_secret: String,
    pub ids: SlackIds,
    pub key: String,
}

pub fn env_file(a: &Answers) -> Result<String> {
    let mut out = String::from(
        "# Written by hoot init. Keep this file private: it holds the Slack tokens\n\
         # and the encryption key. Back up HOOT_ENCRYPTION_KEY apart from the\n\
         # database; without it the saved credentials cannot be opened.\n\
         # Load it with: set -a; . ./hoot.env; set +a\n\
         # or with EnvironmentFile= in a systemd unit.\n",
    );
    let bind = if a.tls.is_some() {
        "0.0.0.0:443"
    } else {
        "127.0.0.1:3000"
    };
    let mut lines = vec![
        ("DATABASE_URL", a.database_url.as_str()),
        ("HOOT_PUBLIC_URL", a.public_url.as_str()),
        ("HOOT_BIND", bind),
    ];
    if let Some((cert, key)) = &a.tls {
        lines.push(("HOOT_TLS_CERT", cert));
        lines.push(("HOOT_TLS_KEY", key));
    }
    lines.extend([
        ("HOOT_ENCRYPTION_KEY_ID", "v1"),
        ("HOOT_ENCRYPTION_KEY", a.key.as_str()),
        ("SLACK_TRANSPORT", "socket"),
        ("SLACK_INSTALLATION_GENERATION", "1"),
        ("SLACK_TEAM_ID", a.ids.team_id.as_str()),
        ("SLACK_APP_ID", a.ids.app_id.as_str()),
        ("SLACK_BOT_USER_ID", a.ids.bot_user_id.as_str()),
        ("SLACK_BOT_TOKEN", a.bot_token.as_str()),
        ("SLACK_APP_TOKEN", a.app_token.as_str()),
        ("SLACK_OIDC_CLIENT_ID", a.client_id.as_str()),
        ("SLACK_OIDC_CLIENT_SECRET", a.client_secret.as_str()),
    ]);
    for (name, value) in lines {
        out.push_str(&env_line(name, value)?);
    }
    Ok(out)
}

struct Prompt<R> {
    input: R,
}

impl<R: BufRead> Prompt<R> {
    fn line(&mut self) -> Result<String> {
        let mut line = String::new();
        let read = self.input.read_line(&mut line)?;
        ensure!(read > 0, "No more input. Run hoot init in a terminal");
        Ok(line.trim().to_owned())
    }

    fn ask(&mut self, question: &str, default: Option<&str>) -> Result<String> {
        loop {
            match default {
                Some(d) => print!("{question} [{d}]: "),
                None => print!("{question}: "),
            }
            io::stdout().flush()?;
            let answer = self.line()?;
            match (answer.is_empty(), default) {
                (false, _) => return Ok(answer),
                (true, Some(d)) => return Ok(d.to_owned()),
                (true, None) => println!("  An answer is needed."),
            }
        }
    }

    fn secret(&mut self, question: &str) -> Result<String> {
        loop {
            print!("{question} (hidden): ");
            io::stdout().flush()?;
            let echo = Echo::off();
            let answer = self.line();
            drop(echo);
            println!();
            let answer = answer?;
            if !answer.is_empty() {
                return Ok(answer);
            }
            println!("  An answer is needed.");
        }
    }

    fn yes(&mut self, question: &str) -> Result<bool> {
        let answer = self.ask(&format!("{question} (y/n)"), Some("y"))?;
        Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
    }
}

/// Turns terminal echo off while a secret is typed, and back on when dropped.
struct Echo {
    #[cfg(unix)]
    saved: Option<libc::termios>,
}

impl Echo {
    #[cfg(unix)]
    fn off() -> Self {
        // SAFETY: tcgetattr and tcsetattr only read and write the termios
        // struct for standard input; a failure leaves echo as it was.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::isatty(0) != 1 || libc::tcgetattr(0, &mut t) != 0 {
                return Self { saved: None };
            }
            let saved = t;
            t.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            Self { saved: Some(saved) }
        }
    }
    #[cfg(not(unix))]
    fn off() -> Self {
        Self {}
    }
}

impl Drop for Echo {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(saved) = self.saved {
            // SAFETY: restores the attributes read in `off`.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &saved) };
        }
    }
}

fn token(value: String, prefix: &str, what: &str) -> Result<String> {
    ensure!(
        value.starts_with(prefix),
        "The {what} starts with {prefix}. Check that you copied the right value"
    );
    Ok(value)
}

fn write_private(path: &Path, contents: &str, force: bool) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if force {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).with_context(|| {
        if path.exists() {
            format!(
                "{} already exists. Use --force to replace it",
                path.display()
            )
        } else {
            format!("Cannot write {}", path.display())
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// Run the wizard on standard input and output.
pub async fn run(options: Options) -> Result<()> {
    if options.out.exists() && !options.force {
        bail!(
            "{} already exists. Use --force to replace it, or --out for another file",
            options.out.display()
        );
    }
    let stdin = io::stdin();
    let mut p = Prompt {
        input: stdin.lock(),
    };
    println!("Hoot setup\n");
    println!("Hoot needs an HTTPS address that your browser can open, for Slack sign-in.");
    println!(
        "Slack itself connects over Socket Mode, so nothing has to reach Hoot from outside.\n"
    );

    let public_url = loop {
        let answer = p.ask(
            "Public HTTPS address, for example https://hoot.example.com",
            None,
        )?;
        match crate::config::origin(&answer) {
            Ok(url) => break url,
            Err(e) => println!("  {e}"),
        }
    };
    let tls = if p.yes("Does a reverse proxy or tunnel already serve HTTPS for this address?")? {
        None
    } else {
        println!("  Hoot will serve HTTPS itself on port 443.");
        let cert = p.ask("Path to the certificate chain (PEM)", None)?;
        let key = p.ask("Path to its private key (PEM)", None)?;
        Some((cert, key))
    };

    println!("\nPostgreSQL. One role that owns the database is enough for a small setup.");
    println!("Separate migration and service roles are described in docs/installation.md.");
    let database_url = loop {
        let url = p.ask("Database URL", Some(DEFAULT_DATABASE))?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .connect(&url)
            .await;
        match pool {
            Ok(pool) => {
                if p.yes("Apply the database migrations now with this role?")? {
                    crate::MIGRATIONS
                        .run(&pool)
                        .await
                        .context("Migration failed")?;
                    println!("  Migrations are current.");
                }
                pool.close().await;
                break url;
            }
            Err(_) => {
                println!("  Cannot connect with that URL. Check the server, role and password.")
            }
        }
    };

    let link = manifest_link(&manifest(&public_url));
    println!("\nSlack app");
    println!("1. Open this link while signed in to your Slack workspace. It creates the app");
    println!("   with the redirect URL, Socket Mode, scopes and events already set:\n");
    println!("{link}\n");
    println!("2. Choose the workspace, review and select Create.");
    println!("3. Under Install App, select Install to Workspace and allow it.");
    println!("4. Under Basic Information, App-Level Tokens, generate a token with the");
    println!("   connections:write scope.\n");

    let (bot_token, ids) = loop {
        let bot = token(
            p.secret("Bot User OAuth Token (OAuth & Permissions, xoxb-)")?,
            "xoxb-",
            "bot token",
        );
        let bot = match bot {
            Ok(bot) => bot,
            Err(e) => {
                println!("  {e}");
                continue;
            }
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        match slack_ids(&http, &bot).await {
            Ok(ids) => {
                println!(
                    "  Workspace {} ({}), app {}, bot user {}.",
                    if ids.team.is_empty() { "?" } else { &ids.team },
                    ids.team_id,
                    ids.app_id,
                    ids.bot_user_id
                );
                if p.yes("Is this the right workspace?")? {
                    break (bot, ids);
                }
            }
            Err(e) => println!("  {e}"),
        }
    };
    let app_token = loop {
        match token(
            p.secret("App-level token (Basic Information, xapp-)")?,
            "xapp-",
            "app-level token",
        ) {
            Ok(t) => break t,
            Err(e) => println!("  {e}"),
        }
    };
    println!("\nFrom Basic Information, App Credentials:");
    let client_id = p.ask("Client ID", None)?;
    let client_secret = p.secret("Client Secret")?;

    let answers = Answers {
        public_url,
        database_url,
        tls,
        bot_token,
        app_token,
        client_id,
        client_secret,
        ids,
        key: new_key(),
    };
    let contents = env_file(&answers).map_err(|e| anyhow!("{e}"))?;
    write_private(&options.out, &contents, options.force)?;

    let file = options.out.display();
    println!("\nWrote {file}. Only your user can read it.");
    println!("Back up HOOT_ENCRYPTION_KEY somewhere other than the database backups.\n");
    println!("Next:");
    println!("  set -a; . ./{file}; set +a");
    println!("  hoot check");
    println!("  hoot serve");
    println!(
        "Then open {} and sign in with Slack as a workspace owner or admin to claim Hoot.",
        answers.public_url
    );
    println!("The dashboard checklist walks you through OpenRouter, a data source and a channel.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_parse() {
        assert_eq!(
            Options::parse::<&str>(&[]).unwrap(),
            Options {
                out: PathBuf::from("hoot.env"),
                force: false
            }
        );
        assert_eq!(
            Options::parse(&["--out", "/etc/hoot/hoot.env", "--force"]).unwrap(),
            Options {
                out: PathBuf::from("/etc/hoot/hoot.env"),
                force: true
            }
        );
        assert!(Options::parse(&["--out"]).is_err());
        assert!(Options::parse(&["--yes"]).is_err());
    }

    #[test]
    fn manifest_matches_the_slack_guide() {
        let m = manifest("https://hoot.example.com");
        assert_eq!(
            m["oauth_config"]["redirect_urls"][0],
            "https://hoot.example.com/auth/slack/callback"
        );
        assert_eq!(m["settings"]["socket_mode_enabled"], true);
        assert_eq!(m["settings"]["interactivity"]["is_enabled"], true);
        let scopes = m["oauth_config"]["scopes"]["bot"].as_array().unwrap();
        for required in [
            "app_mentions:read",
            "channels:history",
            "channels:read",
            "users:read",
            "chat:write",
            "reactions:write",
        ] {
            assert!(scopes.iter().any(|s| s == required), "{required}");
        }
        assert_eq!(
            m["settings"]["event_subscriptions"]["bot_events"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        let link = manifest_link(&m);
        assert!(link.starts_with("https://api.slack.com/apps?new_app=1&manifest_json=%7B"));
        assert!(!link.contains(' ') && !link.contains('"'));
    }

    #[test]
    fn slack_ids_come_from_auth_test_and_bots_info() {
        let auth =
            json!({"ok":true,"team":"Acme","team_id":"T012AB","user_id":"U0BOT","bot_id":"B0BOT"});
        let (team, team_id, user, bot) = parse_auth(&auth).unwrap();
        assert_eq!(
            (team.as_str(), team_id.as_str(), user.as_str(), bot.as_str()),
            ("Acme", "T012AB", "U0BOT", "B0BOT")
        );
        let info = json!({"ok":true,"bot":{"id":"B0BOT","user_id":"U0BOT","deleted":false,"app_id":"A0APP"}});
        assert_eq!(parse_bot(&info, "B0BOT", "U0BOT").unwrap(), "A0APP");
        // A user token has no bot_id, and a mismatched bot is refused.
        assert!(parse_auth(&json!({"ok":true,"team_id":"T1","user_id":"U1"})).is_err());
        assert!(parse_auth(&json!({"ok":false})).is_err());
        assert!(parse_bot(&info, "B0OTHER", "U0BOT").is_err());
        let deleted = json!({"ok":true,"bot":{"id":"B0BOT","user_id":"U0BOT","deleted":true,"app_id":"A0APP"}});
        assert!(parse_bot(&deleted, "B0BOT", "U0BOT").is_err());
        assert!(id_like(&json!("T01; rm"), "T").is_none());
    }

    #[test]
    fn env_file_has_every_required_variable() {
        let answers = Answers {
            public_url: "https://hoot.example.com".into(),
            database_url: "postgresql://hoot:p%40ss@localhost/hoot".into(),
            tls: None,
            bot_token: "xoxb-1".into(),
            app_token: "xapp-1".into(),
            client_id: "123.456".into(),
            client_secret: "secret".into(),
            ids: SlackIds {
                team: "Acme".into(),
                team_id: "T1".into(),
                bot_user_id: "U1".into(),
                bot_id: "B1".into(),
                app_id: "A1".into(),
            },
            key: new_key(),
        };
        let text = env_file(&answers).unwrap();
        assert!(text.contains("HOOT_BIND='127.0.0.1:3000'\n"));
        assert!(!text.contains("HOOT_TLS_CERT"));
        assert!(!text.contains("MIGRATION_DATABASE_URL"));
        for name in [
            "DATABASE_URL",
            "HOOT_PUBLIC_URL",
            "HOOT_ENCRYPTION_KEY",
            "HOOT_ENCRYPTION_KEY_ID",
            "SLACK_TEAM_ID",
            "SLACK_APP_ID",
            "SLACK_BOT_USER_ID",
            "SLACK_INSTALLATION_GENERATION",
            "SLACK_APP_TOKEN",
            "SLACK_BOT_TOKEN",
            "SLACK_OIDC_CLIENT_ID",
            "SLACK_OIDC_CLIENT_SECRET",
        ] {
            assert!(text.contains(&format!("\n{name}='")), "{name}");
        }
        assert_eq!(STANDARD.decode(new_key()).unwrap().len(), 32);
        assert_ne!(new_key(), new_key());
        assert!(env_line("X", "it's").is_err());
        assert!(env_line("X", "a\nB=c").is_err());
    }

    #[test]
    fn prompts_use_defaults_and_retry_empty_answers() {
        let mut p = Prompt {
            input: io::Cursor::new("\n\nvalue\nn\n"),
        };
        assert_eq!(p.ask("Database", Some("d")).unwrap(), "d");
        assert_eq!(p.ask("Name", None).unwrap(), "value");
        assert!(!p.yes("Ok?").unwrap());
        assert!(p.ask("More", None).is_err());
    }

    #[test]
    fn existing_files_are_kept_without_force() {
        let dir = std::env::temp_dir().join(format!("hoot-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hoot.env");
        write_private(&path, "A='1'\n", false).unwrap();
        assert!(write_private(&path, "A='2'\n", false).is_err());
        write_private(&path, "A='3'\n", true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "A='3'\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
