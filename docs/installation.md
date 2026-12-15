# Install Hoot

Hoot runs as one process for one Slack workspace. You need PostgreSQL, a browser-accessible HTTPS origin, and permission to install an internal Slack app. Choose a public internal channel whose readers may see the same provider summaries. You can connect OpenRouter and your first data source after the first login.

## 1. Get the executable

Use the release executable for your platform, or build from the repository with stable Rust, a C toolchain, Make, Bun 1.3, Node.js 22.12 or later and npm. Install system CA certificates for outbound HTTPS.

```sh
make bootstrap
make check
cargo build --release --locked
./target/release/hoot --version
```

The executable includes the React dashboard, these guides, and SQLx migrations. Copy `target/release/hoot` to a directory on the service user's `PATH`. The host running Hoot needs no Bun or Node.js installation, web assets, source checkout or Rust toolchain.

## 2. Prepare PostgreSQL

Use a dedicated database and separate migration and service roles. In a fresh cluster a database administrator can run the following in `psql`. The password prompts keep credentials out of command history. For managed PostgreSQL, use the equivalent roles and URLs from your provider.

```postgresql
CREATE ROLE hoot_migrator LOGIN;
CREATE ROLE hoot_app LOGIN;
\password hoot_migrator
\password hoot_app
CREATE DATABASE hoot OWNER hoot_migrator;
```

Inject `MIGRATION_DATABASE_URL` for the migration command alone. For example, the URL without a password would be `postgresql://hoot_migrator@localhost/hoot`. Configure verified TLS for network connections. Run `hoot migrate`. A second run should report that migrations are current.

Connect to the **hoot** database as the schema owner and grant runtime access. Repeat the grants after migrations introduce new tables.

```sql
GRANT CONNECT ON DATABASE hoot TO hoot_app;
GRANT USAGE ON SCHEMA public TO hoot_app;
GRANT SELECT ON _sqlx_migrations TO hoot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON workspace, dashboard_owner,
    dashboard_admin, dashboard_login, dashboard_session, connection_credentials,
    queue_threads, queue_inbox, queue_runs, channel_settings, channel_invitations, plugin_credentials TO hoot_app;
GRANT SELECT ON channel_workspace TO hoot_app;
GRANT INSERT ON audit_log TO hoot_app;
GRANT USAGE ON SEQUENCE audit_log_id_seq TO hoot_app;
```

Migration 0015 adds the plugin_credentials table. Reapply the grants above before serving traffic. Existing grants stay in connection_credentials.

### Upgrading app credentials

1. Back up PostgreSQL and separately secure the original HOOT_ENCRYPTION_KEY and HOOT_ENCRYPTION_KEY_ID. Retain the existing environment and key mounts. Keep request bodies out of proxy logs.
2. Migrate and start Hoot. Verify an existing Linear lookup and GitHub repository listing without reconnecting. Keep the registered callback URLs unchanged.
3. Optionally save the same client ID and secret or GitHub App details in **Apps**. Each saved form takes precedence over its environment settings as a unit. Changes take effect without a restart. Hoot never displays saved values. A matching client ID cannot prove that a replacement secret is valid. Verify refresh before retiring the old secret.
4. Disconnect before switching identities or deleting credentials used by a grant. Disconnecting removes the grant separately from the saved app configuration.

For rollback, restore matching environment values and mounts before reverting the binary. Keep the database and current refresh tokens intact. An older binary cannot use dashboard-only client settings. If it rejects the newer migration, use a compatible build or restore the coordinated backup. Restoring stale refresh tokens can require reauthorization.

Migration 0014 preserves your existing channel and reply mode. Reapply the grants above after migrating and add the two [Slack membership events](slack.md).

Remove `MIGRATION_DATABASE_URL` from the runtime environment. Hoot rejects it on `check` and `serve`. Keep `DATABASE_URL` pointed at the same database using `hoot_app`.

## 3. Configure the service

The repository's `.env.example` lists every variable. Inject values into the Hoot process through your service manager. Hoot reads the environment at startup and does not load dotenv files.

| Runtime variable | What to set |
| --- | --- |
| `GITHUB_APP_SLUG`, `GITHUB_APP_ID`, `GITHUB_APP_OWNER`, `GITHUB_APP_PRIVATE_KEY_FILE` | Optional fallback for [GitHub App installation](github.md). Supply all four together. |
| `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` | Optional pair for [GitHub App OAuth](github.md). Register `/auth/github/callback` on the public origin. |
| `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` | Optional pair for the [Linear OAuth app](linear.md). Register `/auth/linear/callback` on the public Hoot origin. |
| `DATABASE_URL` | Runtime PostgreSQL connection, for example `postgresql://hoot_app@localhost/hoot` with credentials supplied securely. |
| `HOOT_PUBLIC_URL` | HTTPS origin only, such as `https://hoot.example.com`. Include the port if nonstandard. |
| `HOOT_BIND` | Default `127.0.0.1:3000` for a reverse proxy on the same host. |
| `HOOT_TLS_CERT` and `HOOT_TLS_KEY` | For direct HTTPS, supply both PEM paths and set the bind address and port. For a loopback HTTPS proxy, leave both unset. |
| `HOOT_ENCRYPTION_KEY` | Base64 encoding of 32 random bytes. Generate once with `openssl rand -base64 32` in a private terminal. |
| `HOOT_ENCRYPTION_KEY_ID` | A stable label such as `v1` for that specific encryption key. |

Store the encryption key and its ID in a secret manager, separately from database backups. Every restart must use the same key and ID to decrypt saved credentials. Restrict access to the service environment, database and backups.

If a reverse proxy terminates HTTPS, forward requests to the loopback address, preserve the browser's `Origin` and cookies, and pass through the Slack callback query. Disable logging of request bodies, callback queries and credentials. The service needs outbound TLS to Slack, OpenRouter and Sentry.

## 4. Connect the workspace

1. Follow [Set up Slack](slack.md) for the app, scopes, redirect URL and all eight `SLACK_` variables. The bot token, app-level token and sign-in client secret serve different purposes.
2. Run `hoot check`. It checks database migrations, the Slack bot and saved credentials. A fresh installation also checks the Socket Mode handshake. A passed check still requires a browser login to verify the redirect and sign-in credentials.
3. Start one instance with `hoot serve`. Open `HOOT_PUBLIC_URL`. Choose **Sign in with Slack** as an active Slack workspace owner or admin and confirm **Claim ownership**. Hoot starts paused.
4. In **Apps**, [set up OpenRouter](openrouter.md) and at least one of [GitHub](github.md), [Sentry](sentry.md), [Linear](linear.md) or [Datadog](datadog.md). Allow outbound HTTPS to the connected services, including `github.com` and `api.github.com` for GitHub, `api.linear.app` for Linear and the selected regional API site for Datadog. Tests expire after five minutes or a restart. Saving a key does not activate replies.
5. Invite Hoot to each channel. Open the setup link or **Activation → Add channel**, verify the channel and select its sources. Select **Activate Hoot**. OpenRouter can charge for setup probes and answers.

## 5. Verify and operate

Use `@Hoot sentry 30m`, `@Hoot linear ENG-42` with a real issue key, or `@Hoot datadog` for a connected source in the selected channel. Check for an addressed reply under that message. Have a teammate ask a follow-up in the same thread. Each thread has its own context. Shared replies are visible to everyone who can read channel history. Avoid posting credentials or private data.

**Pause Hoot** stops questions and blocks pending answers everywhere. **Pause this channel** affects one channel. Setup links can still be sent on invitation. It cannot recall posts already sent to Slack. A model change applies to new questions. Replacing a credential or changing the source requires another activation. Changing startup environment variables requires restarting the process.

| Symptom | What to check |
| --- | --- |
| Migration or permission error | Compare the database names in both URLs. Run migrations with the migration role, apply grants in the correct database and verify the binary matches the schema. |
| Service refuses to start | Check missing variables, both TLS paths or a loopback bind, key length and key ID. Ensure the migration URL is absent. |
| Login fails or the channel is missing | Check [Slack setup](slack.md), the callback origin, app invitation and bot scopes. |
| Provider test fails | Follow the troubleshooting steps for [OpenRouter](openrouter.md) or [Sentry](sentry.md). Failed replacements keep the previous configuration. |
