# Hoot

Hoot investigates Sentry issues in shared Slack threads in one approved channel. One Rust executable serves the dashboard, connects to Slack over Socket Mode, and runs four PostgreSQL-backed workers. The dashboard, owl artwork and SQLx migrations are embedded. There is no separate frontend server, Redis, MCP server or personal vendor login.

## Build and test

Install stable Rust via rustup, Make, a C toolchain and system CA certificates. On Debian, install `build-essential` and `ca-certificates`. Rustup reads [rust-toolchain.toml](rust-toolchain.toml).

```sh
make bootstrap
make check
cargo build --release --locked
./target/release/hoot --help
```

`make check` runs rustfmt, Clippy with warnings denied and the offline test suite. Use `make format` to apply formatting. The PostgreSQL suite needs a **disposable** server and a role with permission to create test databases. It creates and drops isolated databases through SQLx. Never point it at a production instance.

```sh
DATABASE_URL=postgresql://localhost/hoot_test make test-db
```

That suite includes the [end-to-end pilot](src/pilot.rs). It exercises claim, setup, activation, concurrent questions, an out-of-order reply, history, a live model change, a worker restart, ambiguous delivery, pause and revocation. Slack, Sentry and OpenRouter responses are synthetic. The Socket Mode tests use a local WebSocket. No workspace messages are sent by the tests.

## Install

1. Provision PostgreSQL with a dedicated database and distinct migration and application roles. Run `hoot migrate` with only the migration role's `MIGRATION_DATABASE_URL`. Re-running checks the embedded migrations. Use PostgreSQL TLS when crossing a network.
2. Grant the application role access to the tables and sequences. Keep schema changes and the migration credentials out of the runtime. See the example below.
3. Create an internal Slack app for one workspace. Enable Socket Mode. Generate an app token with `connections:write`. Grant the bot `users:read`, `app_mentions:read`, `channels:read`, `channels:history` and `chat:write`. Subscribe to the bot events `app_mention` and `message.channels`. Install the app and invite the bot to an internal public channel.
4. Enable Sign in with Slack using the separate `openid profile` login flow. Register the exact redirect URI `https://hoot.example.com/auth/slack/callback` under your public origin. The login client ID and secret are Slack app credentials. Pin the workspace ID, app ID, and bot **user** ID obtained from the installation. Use a positive installation generation and increment it on reinstall.
5. Inject the values in [.env.example](.env.example) as environment variables. Generate a unique encryption key using `openssl rand -base64 32`. Store it and the version in a secret manager, separate from database backups. Keep the service behind an HTTPS reverse proxy on loopback, or configure both TLS PEM paths for direct HTTPS. Forward the original browser origin. Disable request body and callback query logging at the proxy.
6. Run `hoot check` and then `hoot serve`. The former checks the DB migration checksums, Slack bot identity, configured credential decryptability and any active channel. Provider keys can be absent on first start. On first setup and while paused, the check opens a short-lived Socket Mode connection and validates the Slack app ID. Activation repeats the handshake. An active installation skips this probe to avoid competing for incoming events. Use one service instance so short-lived credential tests and saves reach the same process.

Example runtime grants for a dedicated database, run as the schema owner after migration. Adapt the role names and repeat grants after adding tables.

```sql
GRANT CONNECT ON DATABASE hoot TO hoot_app;
GRANT USAGE ON SCHEMA public TO hoot_app;
GRANT SELECT ON _sqlx_migrations TO hoot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON workspace, dashboard_owner,
    dashboard_admin, dashboard_login, dashboard_session, connection_credentials,
    queue_threads, queue_inbox, queue_runs TO hoot_app;
GRANT INSERT ON audit_log TO hoot_app;
GRANT USAGE ON SEQUENCE audit_log_id_seq TO hoot_app;
```

## Connect the pilot

Hoot starts paused. Sign in as an active Slack workspace owner or admin and confirm the first claim. The atomic claim stays closed across reinstalls. The Hoot owner can add and remove dashboard admins and transfer ownership to an existing admin after a recent login. These roles control settings only.

* **Apps → OpenRouter** — Enter a dedicated workspace API key with a spend limit. Load the account catalog and search by name, provider or exact ID. Pick a text chat model, test the route and save. The synthetic probe checks native tool use when available. A model change using the existing key takes effect on new requests. In-flight requests retain their model. Hoot never picks a replacement model silently.
* **Apps → Sentry** — Use a dedicated Sentry integration with project and issue read access (`project:read` and `event:read`). Choose one organization slug, project slug and environment suitable for everyone who can read this channel. Hoot verifies them at `sentry.io` and returns up to five grouped issue summaries with UTC time bounds, safe error categories, counts and canonical links. Raw events, exception text and stack traces stay in Sentry.
* **Activation** — Verify the channel and review the audience before enabling Hoot. Everyone eligible in the selected channel has the same read access. Anyone who can read its history can see shared answers. Private channels, DMs and externally shared channels are excluded. Group syncing, per-user rules and private answers are outside this pilot.

Ask `@Hoot what checkout errors appeared in the past 30 minutes?` or use `@Hoot sentry 30m` for an explicit lookup with any chat model. The latter accepts 1–60 minutes. A text-only model can discuss shared evidence. It cannot initiate service reads. Each participant gets a separately addressed reply under the original root. A teammate can follow up without another mention for 30 minutes after the last admitted question. A later question can see up to 12 prior confirmed turns from that root, within the input budget.

### Operating limits and recovery

* Hoot sends admitted question text, bounded same-thread history and eligible summaries to the selected OpenRouter route. Avoid sharing secrets in Slack. Use the dedicated key's spend limit for a hard aggregate cap. The adapter requires parameter support, disables fallback and provider data collection, caps provider prices at USD 20 per million input tokens and USD 80 per million output tokens with no fixed request charge, and allows at most two 700-token completions per run. A listed model can fail testing if it has no qualifying route.
* Use **Pause Hoot** to stop intake and block queued delivery. An existing admin session can pause during a Slack outage. Resuming requires live verification. An HTTP post that already reached Slack cannot be recalled. Changing the channel, Sentry selection, or a provider key requires review and activation again. A normal model-only change keeps the channel active. The shared [access policy](src/policy.rs) checks the trusted caller, channel, source and delivery scope. The same checks apply to fixed lookups and native tool calls.
* Credentials are sealed using XChaCha20-Poly1305 with fresh nonces and authenticated version metadata. Tests are session-bound and expire after five minutes or a restart. Failed tests keep the working bundle intact. To rotate a service credential, test and save its replacement in Apps, reactivate, verify a lookup, then revoke the old token.
* For a master-key change, pause and stop Hoot. Keep a protected backup with its corresponding key version. In a DB transaction remove both credential rows for this workspace, clear the corresponding provider settings and key revisions, and increment scope, model and settings revisions. Start with the new external key and ID, re-enter both service credentials and reactivate. There is no automatic re-encryption command.
* Back up PostgreSQL and retain corresponding encryption keys separately. Message and reply content is stored in PostgreSQL for up to 24 hours plus cleanup lag. Deduplication identifiers last seven days. Protect the database and backups as sensitive. The audit trail records account IDs, run IDs, operations, policy reasons and admin actions. It does not store raw prompts or credentials.
* Workers use two-minute leases. Slack acknowledgement follows durable admission. A verified bot echo can confirm a post if the HTTP response was lost. An ambiguous send without any receipt stays unconfirmed and is never blindly replayed. A definite rate limit can be retried. A Sentry outage is reported as unavailable, never treated as a healthy service. Unverified membership or a revoked scope suppresses delivery.
* To roll back, pause Hoot, stop workers and preserve the database. Reuse the previous binary only if its migration checksums match. Otherwise restore the matching backup and key into an isolated database, start the restored workspace paused and invalidate any restored queue by incrementing its scope revision before accepting traffic. Verify ownership, Slack installation, provider identities and channel before reactivation.

## Implementation map

| Responsibility | Code |
| --- | --- |
| Configuration, CLI and HTTPS server | [config.rs](src/config.rs), [main.rs](src/main.rs), [web.rs](src/web.rs) |
| Slack OIDC, ownership and sessions | [auth.rs](src/auth.rs) |
| Admin UI, model picker and credential rotation | [assets](assets), [settings.rs](src/settings.rs) |
| Socket Mode, membership and posting | [slack.rs](src/slack.rs), [socket.rs](src/slack/socket.rs) |
| Durable thread history and outbox | [queue.rs](src/queue.rs), [migrations](migrations) |
| Authorization, dispatch and evidence | [policy.rs](src/policy.rs), [worker.rs](src/worker.rs), [providers](src/providers) |
