//! `hoot init`: an interactive first-run setup in the terminal.
//!
//! Creates one Slack app from a manifest, completes its first authorized
//! installation and writes a new private environment file. Fresh databases only;
//! upgrading Hoot never invokes this wizard.
mod slack_setup;
mod tailscale;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::RngCore;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SLACK_API: &str = "https://slack.com/api";
const DEFAULT_OUT: &str = "hoot.env";
const DEFAULT_DATABASE: &str = "postgresql://hoot@localhost/hoot";

/// Required channel tools, native agent status, visuals and private approval delivery.
/// Private DM memory remains opt-in; no `im:history` or `message.im` subscription.
pub const BOT_SCOPES: [&str; 9] = [
    "app_mentions:read",
    "channels:history",
    "channels:read",
    "users:read",
    "chat:write",
    "reactions:write",
    "im:write",
    "assistant:write",
    "files:write",
];
pub const BOT_EVENTS: [&str; 5] = [
    "app_mention",
    "message.channels",
    "member_joined_channel",
    "member_left_channel",
    "agent_session_stopped",
];

/// Options for interactive or agent-assisted fresh setup and offline manifest export.
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub out: PathBuf,
    pub answers: Option<PathBuf>,
    pub manifest_origin: Option<String>,
    pub team: Option<String>,
}

impl Options {
    pub fn parse<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Result<Self> {
        let mut options = Self {
            out: PathBuf::from(DEFAULT_OUT),
            answers: None,
            manifest_origin: None,
            team: None,
        };
        let mut args = args.iter().map(AsRef::as_ref);
        while let Some(arg) = args.next() {
            if arg == "--out" {
                options.out = PathBuf::from(args.next().context("--out needs a file path")?);
            } else if arg == "--answers" {
                options.answers = Some(PathBuf::from(
                    args.next().context("--answers needs a file path")?,
                ));
            } else if arg == "--manifest" {
                let value = args
                    .next()
                    .and_then(|v| v.to_str())
                    .context("--manifest needs an HTTPS origin")?;
                options.manifest_origin = Some(crate::config::origin(value)?);
            } else if arg == "--team" {
                let value = args
                    .next()
                    .and_then(|v| v.to_str())
                    .context("--team needs a workspace ID")?;
                options.team = Some(
                    id_like(&json!(value), "T")
                        .context("--team needs a Slack workspace ID beginning with T")?,
                );
            } else if arg == "--force" {
                bail!(
                    "Fresh setup never replaces an encryption key or configuration. Use the documented upgrade procedure."
                );
            } else {
                bail!(
                    "Unsupported init argument. Usage: hoot init [--out PATH] [--answers FILE] [--team ID] | --manifest HTTPS_ORIGIN"
                );
            }
        }
        if options.manifest_origin.is_some() {
            ensure!(
                options.answers.is_none()
                    && options.team.is_none()
                    && options.out == Path::new(DEFAULT_OUT),
                "--manifest is an offline export and cannot be combined with setup options"
            );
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
            "agent_view": { "agent_description": "Shared team investigations in Slack threads" },
            "app_home": { "messages_tab_enabled": true, "messages_tab_read_only_enabled": true, "agent_tasks_enabled": false },
        },
        "oauth_config": {
            "redirect_urls": [format!("{public_url}/auth/slack/callback"), format!("{public_url}{}", slack_setup::CALLBACK)],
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

async fn slack_ids(http: &reqwest::Client, api: &str, bot_token: &str) -> Result<SlackIds> {
    let auth: Value = http
        .post(format!("{api}/auth.test"))
        .bearer_auth(bot_token)
        .send()
        .await
        .context("Cannot reach slack.com")?
        .json()
        .await
        .context("Unexpected answer from Slack")?;
    let (team, team_id, bot_user_id, bot_id) = parse_auth(&auth)?;
    let info: Value = http
        .get(format!("{api}/bots.info"))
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
    /// This machine's Tailscale name, when live previews open on its ports.
    pub preview_host: Option<String>,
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
    if let Some(host) = &a.preview_host {
        lines.push(("HOOT_PREVIEW_TLS", "tailscale"));
        lines.push(("HOOT_PREVIEW_HOST", host));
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

    fn secret_with_default(&mut self, question: &str, default: Option<&str>) -> Result<String> {
        loop {
            print!("{question} (hidden): ");
            io::stdout().flush()?;
            let echo = Echo::off()?;
            let answer = self.line();
            drop(echo);
            println!();
            let answer = answer?;
            if !answer.is_empty() {
                return Ok(answer);
            }
            if let Some(default) = default {
                return Ok(default.to_owned());
            }
            println!("  An answer is needed.");
        }
    }

    fn secret(&mut self, question: &str) -> Result<String> {
        self.secret_with_default(question, None)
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
    fn off() -> Result<Self> {
        // SAFETY: tcgetattr and tcsetattr only read and write the termios
        // struct for standard input. Fail instead of risking echoing a secret.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::isatty(0) != 1 {
                return Ok(Self { saved: None });
            }
            ensure!(
                libc::tcgetattr(0, &mut t) == 0,
                "Cannot disable terminal echo; use protected stdin instead"
            );
            let saved = t;
            t.c_lflag &= !libc::ECHO;
            ensure!(
                libc::tcsetattr(0, libc::TCSANOW, &t) == 0,
                "Cannot disable terminal echo; use protected stdin instead"
            );
            Ok(Self { saved: Some(saved) })
        }
    }
    #[cfg(not(unix))]
    fn off() -> Result<Self> {
        Ok(Self {})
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
        value.starts_with(prefix)
            && value.len() > prefix.len()
            && value.len() <= 4096
            && value.bytes().all(|b| b.is_ascii_graphic() && b != b'\''),
        "The {what} starts with {prefix}. Check that you copied the right value"
    );
    Ok(value)
}

fn create_private(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).with_context(|| {
        format!(
            "Cannot create {}; existing files are never replaced",
            path.display()
        )
    })
}

fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn write_private(path: &Path, contents: &str) -> Result<()> {
    let mut file = create_private(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    sync_parent(path)?;
    Ok(())
}

fn protected_answers(path: &Path) -> Result<impl BufRead> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .context("Cannot open protected answers file")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= 16 * 1024,
        "Use a regular answers file no larger than 16 KiB"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid reads the effective user ID and has no side effects.
        ensure!(
            metadata.mode() & 0o077 == 0 && metadata.uid() == unsafe { libc::geteuid() },
            "Answers file must be owned by this user and not accessible to others (chmod 600)"
        );
    }
    Ok(io::BufReader::new(file))
}

// Recover only the nonsecret ID recorded by a prior create call. If Slack's
// create outcome was uncertain, the operator must first reconcile Your Apps.
fn recover_app(marker: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(marker) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Cannot inspect the earlier Slack setup marker"),
        Ok(_) => {
            let mut file = protected_answers(marker)?;
            let mut line = String::new();
            file.read_line(&mut line)?;
            if line.trim().is_empty() {
                println!(
                    "Earlier Slack app creation had an uncertain result. Check Your Apps before creating or selecting an app."
                );
                Ok(None)
            } else {
                Ok(Some(
                    id_like(&json!(line.trim()), "A")
                        .context("Invalid app ID in earlier setup marker")?,
                ))
            }
        }
    }
}

async fn ensure_fresh(conn: &mut sqlx::PgConnection) -> Result<()> {
    let has_objects: bool = sqlx::query_scalar(
        "SELECT pg_catalog.current_schema() IS DISTINCT FROM 'public' OR EXISTS(SELECT 1 \
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON c.relnamespace=n.oid \
         WHERE pg_catalog.left(n.nspname, 3) <> 'pg_' AND n.nspname <> 'information_schema' \
         AND c.relkind IN ('r','p','v','m','f','S'))",
    )
    .fetch_one(conn)
    .await
    .context("Cannot verify that the database is empty")?;
    ensure!(
        !has_objects,
        "hoot init requires a fresh, dedicated empty database. Do not initialize or migrate an existing installation with this command."
    );
    Ok(())
}

/// Run the wizard. A protected answers file may drive the noncredential input;
/// temporary Slack configuration and manual runtime credentials go via stdin.
pub async fn run(options: Options) -> Result<()> {
    if let Some(origin) = options.manifest_origin {
        println!("{}", serde_json::to_string_pretty(&manifest(&origin))?);
        return Ok(());
    }
    ensure!(
        std::fs::symlink_metadata(&options.out)
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound),
        "Output file already exists or is inaccessible; init never replaces an existing configuration"
    );
    ensure!(
        std::env::var_os("HOOT_ENCRYPTION_KEY").is_none()
            && std::env::var_os("HOOT_ENCRYPTION_KEY_ID").is_none(),
        "Existing Hoot key settings detected. Use the documented upgrade procedure in a separate environment."
    );
    let mut pending_name = options.out.as_os_str().to_owned();
    pending_name.push(".pending");
    let pending = PathBuf::from(pending_name);
    ensure!(
        std::fs::symlink_metadata(&pending).is_err_and(|err| err.kind() == io::ErrorKind::NotFound),
        "An interrupted setup left a private pending configuration at {}. Recover it using the installation guide; do not initialize again.",
        pending.display()
    );
    let input: Box<dyn BufRead> = match &options.answers {
        Some(path) => Box::new(protected_answers(path)?),
        None => Box::new(io::BufReader::new(io::stdin())),
    };
    let mut p = Prompt { input };
    println!("Hoot setup — fresh installation only\n");
    println!("Hoot needs an HTTPS address that your browser can open, for Slack sign-in.");
    println!(
        "Socket Mode needs no public events endpoint; automatic setup uses one temporary HTTPS OAuth callback.\n"
    );

    // An answers file keeps its fixed order of lines, so it gets no extra questions.
    let machine = match options.answers {
        None => tailscale::detect().await,
        Some(_) => None,
    };
    let suggested = machine.as_ref().map(|m| format!("https://{}", m.name));
    if suggested.is_some() {
        println!(
            "This machine is on Tailscale. Press Enter to use its name, which only your tailnet can open.\n"
        );
    }
    let public_url = loop {
        let answer = p.ask(
            "Public HTTPS address, for example https://hoot.example.com",
            suggested.as_deref(),
        )?;
        match crate::config::origin(&answer) {
            Ok(url) => break url,
            Err(e) if options.answers.is_some() => return Err(e),
            Err(e) => println!("  {e}"),
        }
    };
    let on_tailscale = suggested.as_ref() == Some(&public_url);
    let tls = if on_tailscale
        || p.yes("Does a reverse proxy or tunnel already serve HTTPS for this address?")?
    {
        None
    } else {
        println!("  Hoot will serve HTTPS itself on port 443.");
        let cert = p.ask("Path to the certificate chain (PEM)", None)?;
        let key = p.ask("Path to its private key (PEM)", None)?;
        Some((cert, key))
    };
    let mut preview_host = None;
    if let Some(machine) = machine.filter(|_| tls.is_none()) {
        let mut ports = Vec::new();
        if let Ok(previews) = crate::sandbox::preview::tailnet_ports(&public_url, &machine.name) {
            println!(
                "\nHoot can open private live previews on ports of {}.",
                machine.name
            );
            println!("Only your tailnet can open them. They also need the sandbox.");
            if on_tailscale {
                println!(
                    "They then share the dashboard's name, so a hostile preview could sign you out."
                );
            }
            if p.yes("Use Tailscale for live previews?")? {
                ports = previews;
                preview_host = Some(machine.name.clone());
            }
        }
        if on_tailscale {
            ports.insert(0, 443);
        }
        print!("{}", machine.instructions(&ports));
    }

    println!("\nPostgreSQL. One role that owns the database is enough for a small setup.");
    println!("Separate migration and service roles are described in docs/installation.md.");
    let (database_url, mut db) = loop {
        let url = p.secret_with_default(
            "Database URL (blank uses the local hoot database)",
            Some(DEFAULT_DATABASE),
        )?;
        match tokio::time::timeout(
            Duration::from_secs(5),
            <sqlx::PgConnection as sqlx::Connection>::connect(&url),
        )
        .await
        {
            Ok(Ok(mut conn)) => {
                // Session lock serializes concurrent init attempts on this database.
                let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(721548663, 1)")
                    .fetch_one(&mut conn)
                    .await
                    .context("Cannot reserve the database for setup")?;
                ensure!(locked, "Another setup is already running for this database");
                ensure_fresh(&mut conn).await?;
                break (url, conn);
            }
            _ if options.answers.is_some() => bail!(
                "Cannot connect with the protected database URL. Check the server, role and password."
            ),
            _ => {
                println!("  Cannot connect with that URL. Check the server, role and password.")
            }
        }
    };
    ensure!(
        p.yes("Initialize this fresh database after Slack installation succeeds?")?,
        "No changes made. Use the separate-role installation guide instead."
    );

    let mut marker_name = options.out.as_os_str().to_owned();
    marker_name.push(".slack-setup");
    let marker = PathBuf::from(marker_name);
    let automatic =
        p.yes("Create the Slack app automatically using a temporary configuration token?")?;
    let recovering_attempt = std::fs::symlink_metadata(&marker).is_ok();
    if automatic {
        ensure!(
            std::fs::symlink_metadata(&marker)
                .is_err_and(|err| err.kind() == io::ErrorKind::NotFound),
            "Earlier Slack setup attempt recorded at {}. Reconcile it in Slack Your Apps and choose manual setup to recover; do not create another app.",
            marker.display()
        );
    }
    // A separate protected answers file is for the non-Slack input only.
    // Read temporary configuration/runtime credentials from standard input.
    let mut p = if options.answers.is_some() {
        Prompt {
            input: Box::new(io::BufReader::new(io::stdin())) as Box<dyn BufRead>,
        }
    } else {
        p
    };
    let installed = if automatic {
        println!(
            "Generate an App Configuration access token for the intended workspace at https://api.slack.com/apps (not its refresh token)."
        );
        let config_token =
            zeroize::Zeroizing::new(p.secret("Temporary Slack App Configuration access token")?);
        slack_setup::install(
            config_token,
            &public_url,
            tls.as_ref(),
            options.team.as_deref(),
            &manifest(&public_url),
            &marker,
        )
        .await?
    } else {
        let recover = recover_app(&marker)?;
        if let Some(app) = &recover {
            println!("Recover existing Slack app {app} in Your Apps.");
        }
        manual_slack(
            &mut p,
            &public_url,
            options.team.as_deref(),
            recover.as_deref(),
            recovering_attempt,
        )
        .await?
    };
    println!(
        "Verified Slack workspace {}, app {}, bot user {}.",
        installed.ids.team_id, installed.ids.app_id, installed.ids.bot_user_id
    );

    ensure_fresh(&mut db).await?;
    let answers = Answers {
        public_url,
        database_url,
        tls,
        preview_host,
        bot_token: installed.bot_token,
        app_token: installed.app_token,
        client_id: installed.client_id,
        client_secret: installed.client_secret,
        ids: installed.ids,
        key: new_key(),
    };
    let contents = zeroize::Zeroizing::new(env_file(&answers)?);
    // Keep one recoverable private copy of the new installation key and credentials
    // before changing the database. Publish the final file without overwrite only
    // after migration succeeds. An interrupted attempt cannot regenerate a key.
    write_private(&pending, &contents)
        .context("Cannot stage the private configuration; the database was not migrated")?;
    crate::MIGRATIONS
        .run(&mut db)
        .await
        .with_context(|| format!("Fresh database migrations failed. Preserve {} and this Slack app; review the installation recovery instructions", pending.display()))?;
    std::fs::hard_link(&pending, &options.out).with_context(|| format!("Fresh database was migrated. Recover the private configuration at {}; never rerun init or generate another key", pending.display()))?;
    sync_parent(&options.out).context(
        "Cannot make the final configuration durable; preserve the private pending file",
    )?;
    let _ = std::fs::remove_file(&pending);
    if automatic || recovering_attempt {
        let _ = std::fs::remove_file(&marker);
    }
    drop(db);

    let file = options.out.display();
    println!("\nWrote {file}. Only your user can read it.");
    println!("Back up HOOT_ENCRYPTION_KEY somewhere other than the database backups.\n");
    println!("Next: load that private environment file in your service or shell, then run:");
    println!("  hoot check");
    println!("  hoot serve");
    println!(
        "Then open {} and sign in with Slack as a workspace owner or admin to claim Hoot.",
        answers.public_url
    );
    println!("The dashboard checklist walks you through OpenRouter, a data source and a channel.");
    Ok(())
}

async fn manual_slack<R: BufRead>(
    p: &mut Prompt<R>,
    public_url: &str,
    expected_team: Option<&str>,
    expected_app: Option<&str>,
    recovering_attempt: bool,
) -> Result<slack_setup::Installed> {
    println!("\nSlack app");
    if recovering_attempt {
        println!(
            "1. Recover the app for the earlier creation attempt in https://api.slack.com/apps. Do not create a duplicate."
        );
        println!("2. Review the app manifest against the offline output of hoot init --manifest.");
    } else {
        let link = manifest_link(&manifest(public_url));
        println!("1. Open this link while signed in to the intended workspace. It creates the app");
        println!("   with the redirect URL, Socket Mode, scopes and events already set:\n");
        println!("{link}\n");
        println!("2. Choose the workspace, review and select Create.");
    }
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
        let http = slack_setup::client()?;
        match slack_ids(&http, SLACK_API, &bot).await {
            Ok(ids) => {
                ensure!(
                    expected_team.is_none_or(|team| team == ids.team_id),
                    "Slack bot belongs to an unexpected workspace"
                );
                ensure!(
                    expected_app.is_none_or(|app| app == ids.app_id),
                    "Slack bot belongs to a different app than the earlier setup attempt"
                );
                println!(
                    "  Workspace {}, app {}, bot user {}.",
                    ids.team_id, ids.app_id, ids.bot_user_id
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

    Ok(slack_setup::Installed {
        bot_token,
        app_token,
        client_id,
        client_secret,
        ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_parse() {
        assert_eq!(
            Options::parse::<&str>(&[]).unwrap().out,
            Path::new("hoot.env")
        );
        let options = Options::parse(&[
            "--out",
            "/etc/hoot/hoot.env",
            "--answers",
            "/secret/inputs",
            "--team",
            "T123",
        ])
        .unwrap();
        assert_eq!(options.out, Path::new("/etc/hoot/hoot.env"));
        assert_eq!(
            options.answers.as_deref(),
            Some(Path::new("/secret/inputs"))
        );
        assert_eq!(options.team.as_deref(), Some("T123"));
        assert_eq!(
            Options::parse(&["--manifest", "https://hoot.example.com"])
                .unwrap()
                .manifest_origin
                .as_deref(),
            Some("https://hoot.example.com")
        );
        assert!(Options::parse(&["--out"]).is_err());
        assert!(Options::parse(&["--yes"]).is_err());
        assert!(Options::parse(&["--force"]).is_err());
        assert!(Options::parse(&["--team", "E123"]).is_err());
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
            "assistant:write",
            "files:write",
            "im:write",
        ] {
            assert!(scopes.iter().any(|s| s == required), "{required}");
        }
        assert_eq!(
            m["settings"]["event_subscriptions"]["bot_events"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
        assert_eq!(
            m["oauth_config"]["redirect_urls"][1],
            "https://hoot.example.com/auth/slack/install/callback"
        );
        assert!(m["features"]["agent_view"]["agent_description"].is_string());
        assert!(!BOT_SCOPES.contains(&"im:history"));
        assert!(!BOT_EVENTS.contains(&"message.im"));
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
            preview_host: None,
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
        assert!(!text.contains("HOOT_PREVIEW"));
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
        let answers = Answers {
            preview_host: Some("hoot.tail1234.ts.net".into()),
            ..answers
        };
        let text = env_file(&answers).unwrap();
        assert!(text.contains(
            "\nHOOT_PREVIEW_TLS='tailscale'\nHOOT_PREVIEW_HOST='hoot.tail1234.ts.net'\n"
        ));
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
    fn existing_files_are_never_replaced() {
        let dir = std::env::temp_dir().join(format!("hoot-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hoot.env");
        write_private(&path, "A='1'\n").unwrap();
        assert!(write_private(&path, "A='2'\n").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "A='1'\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[sqlx::test(migrations = false)]
    async fn fresh_database_gate_rejects_existing_objects(pool: sqlx::PgPool) {
        let mut conn = pool.acquire().await.unwrap();
        ensure_fresh(&mut conn).await.unwrap();
        sqlx::query("CREATE TABLE existing_hoot_data (id integer)")
            .execute(&mut *conn)
            .await
            .unwrap();
        assert!(ensure_fresh(&mut conn).await.is_err());
        let exists: bool =
            sqlx::query_scalar("SELECT to_regclass('existing_hoot_data') IS NOT NULL")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert!(exists);
    }

    #[cfg(unix)]
    #[test]
    fn protected_answers_reject_public_file_and_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("hoot-answers-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("answers");
        write_private(&path, "https://hoot.example.com\n").unwrap();
        assert!(protected_answers(&path).is_ok());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(protected_answers(&path).is_err());
        let link = dir.join("link");
        symlink(&path, &link).unwrap();
        assert!(protected_answers(&link).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
