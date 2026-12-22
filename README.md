# Hoot

Hoot investigates GitHub repositories, Sentry issues, Linear tickets and Datadog telemetry in shared threads across approved Slack channels. One Rust executable serves the dashboard, connects to Slack over Socket Mode or signed HTTP, and runs four PostgreSQL-backed workers. The React dashboard, setup guides, owl artwork and SQLx migrations are embedded. There is no separate frontend server or Redis. An admin can also connect [hosted MCP servers](docs/installation.md#connect-a-hosted-mcp-server). Two optional sign-ins use a person's own vendor account: [GitHub user OAuth](docs/github.md#optional-user-oauth) for an installed GitHub App, and a member's [personal Linear connection](docs/personal-linear-handoff-staging.md), which an operator enables with environment variables.

Plugin execution requires Linux x86-64 or arm64 with seccomp and Linux 5.9 or later. Landlock, namespaces and the kernel's lock against executable memory are added where the host offers them, and `hoot check` prints which apply. Check the [worker requirements and threat model](packages/sdk/BUNDLES.md#running-isolated-plugins) on every replica before deployment.

## Setup guides

Start with installation, then connect Slack, OpenRouter and at least one of GitHub, Sentry, Linear or Datadog. The guides also ship with the binary under `/docs`. The sign-in screen and the rows under **Connections** link directly to the relevant instructions.

| Guide | What it covers |
| --- | --- |
| [Installation](docs/installation.md) | PostgreSQL roles and grants, migrations, HTTPS, encryption and first start |
| [Slack](docs/slack.md) | App creation, bot scopes, Socket Mode, signed HTTP, sign-in, the first owner and channel activation |
| [OpenRouter](docs/openrouter.md) | Workspace key, cost and privacy limits, model selection, verification and rotation |
| [Sentry](docs/sentry.md) | Project-scoped service account, read permissions, environment, verification and rotation |
| [GitHub](docs/github.md) | GitHub App installation, optional user OAuth, selected repositories and read-only tools |
| [Linear](docs/linear.md) | Project search, confirmed issue changes and follow-ups |
| [Datadog](docs/datadog.md) | Monitor discovery, logs, metrics and APM |

For general hosted MCP tools, add a server directly under **Apps → Connections → Add connection → MCP server** instead of installing a plugin archive. The [installation guide](docs/installation.md) covers reviewing its tools and sharing them with a channel. Existing bundled connectors still handle their scoped and provider-specific workflows.

For optional coding delegation, install the [Cursor Cloud Agents plugin](extensions/cursor/README.md) from its local archive.

## Build and test

Install stable Rust via rustup, Make, a C toolchain, system CA certificates, Bun 1.3.14 and Node.js 22.12 or newer with npm. The repository pins Node 24 and Bun 1.3.14 in `mise.toml`. Use that exact Bun version: Bun minifies the plugin bundles, so with another version the reviewed bundle digests and the committed plugin archives no longer match and their checks fail. On Debian, install `build-essential`, `binutils`, `pkg-config` and `ca-certificates`. Rustup reads [rust-toolchain.toml](rust-toolchain.toml).

```sh
make bootstrap
DATABASE_URL=postgresql://localhost/hoot_test make check
cargo build --release --locked
./target/release/hoot --help
```

`make bootstrap` installs locked dependencies with `npm ci` in the repository root, `ui/` and `packages/sdk/`, then runs Cargo. The root install provides the pinned Oxfmt and Oxlint, so no global tools are needed. Cargo bundles the [React and TypeScript UI](ui/src) and turns the Markdown guides into static HTML in its build directory. Run `make bootstrap` after a clean checkout or lockfile change. Bun bundles every `plugins/<id>/index.ts` found by [build.rs](build.rs), currently the [Linear](plugins/linear/index.ts), [Datadog](plugins/datadog/index.ts), [Sentry](plugins/sentry/index.ts) and [GitHub](plugins/github/index.ts) plugins, into the executable during the Cargo build. Bun and Node.js are needed only for builds and tests. See the [plugin SDK](packages/sdk/README.md) for the host contract.

`make check` runs Oxfmt, Oxlint, the UI type check, rustfmt, Clippy with warnings denied, the Bun tests and the Rust tests outside the PostgreSQL suite. A few of those Rust tests create test databases, so `make check` and `make test` need `DATABASE_URL` set to a disposable PostgreSQL server and stop at once without it. `make format-check` and `make lint` need no database. Oxfmt and Oxlint cover TypeScript and JavaScript in `ui/`, `packages/sdk/` and `plugins/`, including tests, configuration, build scripts and new plugins. They use the shared [.oxfmtrc.json](.oxfmtrc.json) and [.oxlintrc.json](.oxlintrc.json). Dependencies, build output, test reports and ignored files are skipped.

To fix a failed check locally:

* Formatting: run `make format`. It rewrites TypeScript with Oxfmt and Rust with rustfmt. `make format-check` changes nothing and prints a diff for each file Oxfmt would change.
* Lint: `make lint` prints `path:line:column` with the Oxlint rule and a hint. Run `node_modules/.bin/oxlint --fix ui packages/sdk plugins` for the safe automatic fixes and fix the rest by hand. When a finding is deliberate, add `// oxlint-disable-next-line <rule> -- <reason>` above the reported line, or above the dependency array for `react-hooks/exhaustive-deps`.

The [CI workflow](.github/workflows/ci.yml) runs `make format-check`, `make lint`, `make test`, `make test-db` and `make check-archives` for every pull request and every push to `main`, together with the dashboard browser tests and SQL checks of the migrations. The [audit workflow](.github/workflows/audit.yml) runs `cargo audit` and `npm audit` for the three lockfiles on the same events and once a week. Paws closeout runs `make format-check` and `make lint` before it opens a pull request.

Paws requests the native toolchain from [vm.packages](.agents/paws.yaml) on `main`. Runner installation is asynchronous. Closeout waits up to three minutes for the tools before running `make bootstrap`. For a paused run, verify `command -v make cc ld ar pkg-config` on the assigned runner before retrying.

`make test` and the PostgreSQL suite need a **disposable** server and a role with permission to create test databases. They create and drop isolated databases through SQLx. Never point them at a production instance.

```sh
DATABASE_URL=postgresql://localhost/hoot_test make test-db
```

`make check-archives` rebuilds the committed plugin archives ([Cursor](extensions/cursor/plugin.hoot), [Paws](extensions/paws/paws.hoot) and the two queue archives in `src/registry/`) from their sources and fails when the bytes differ. It needs the pinned Bun. [tests/archives.sh](tests/archives.sh) lists each archive and how it is built.

To test the production React bundle, install Playwright Chromium once or supply an existing Chromium executable. The tests intercept all browser requests and use synthetic workspace data.

```sh
(cd ui && npx playwright install chromium)
make test-ui
# With a system browser, use this instead of the two commands above
CHROMIUM_PATH=/usr/bin/chromium make test-ui
```

The PostgreSQL suite includes the [end-to-end pilot](src/pilot.rs). It exercises claim, setup, activation, concurrent questions, an out-of-order reply, history, a live model change, a worker restart, ambiguous delivery, pause and revocation. Slack, Sentry, Linear, Datadog and OpenRouter responses are synthetic. The Socket Mode tests use a local WebSocket. No workspace messages are sent by the tests.

## Connect the pilot

Hoot starts paused. Sign in as an active Slack workspace owner or admin and confirm the first claim. The atomic claim stays closed across reinstalls. The Hoot owner can add and remove dashboard admins and transfer ownership to an existing admin after a recent login. These roles control settings only.

The dashboard sidebar has two sections. **Channels** lists the channels you have opened and **Browse channels**. **Workspace** holds **Connections** and **Settings**. Each app has a row under **Connections** with **Set up** or **Manage**. **Add connection** lists the same apps, **MCP server** for a hosted MCP server and **Manage plugins**. **Settings** has the sections General, Intelligence, Administrators, Security and Advanced.

* **Settings → Intelligence** — The OpenRouter row under **Connections** opens the same page. Enter a dedicated workspace API key with a spend limit. Load the account catalog and search by name, provider or exact ID. Pick a text chat model, test the route and save. The synthetic probe checks native tool use when available. A model change using the existing key takes effect on new requests. In-flight requests retain their model. Hoot never picks a replacement model silently.
* **Connections → Sentry** — Use a Sentry service account scoped to the selected project with `org:read`, `project:read` and `event:read`. Test the token to discover the organization, project and environment. New connections expose all token-visible projects and environments after channel approval. Choose single-project mode to restrict access. Review the verified target before sharing it with the channel. Hoot verifies them at `sentry.io` and returns up to five grouped issue summaries with UTC time bounds, safe error categories, counts and canonical links. Tool-capable models can also request sanitized in-app frames, event metadata, project releases and issue details.
* **Connections → GitHub** — Configure the GitHub App in Connections or through environment variables, select **Install on GitHub** and choose repositories. Approve access separately in each channel. Requires a tool-capable model.
* **Connections → Linear** — Connect a shared Linear OAuth app or service account API keys to discover visible projects and teams. Migration 0010 pauses existing Linear workspaces for access review. Enable writes only if every eligible participant can request changes.
* **Connections → Datadog** — Choose a site, then supply the organization API key and service account application key.
* **Activation** — Invite Hoot and follow its setup link or use **Browse channels → Add channel**. Review the audience and select sources for each channel. Reply modes, history and pending approvals are independent. Everyone eligible in the selected channel has the same read access. Anyone who can read its history can see shared answers. Private channels, DMs and externally shared channels are excluded. Group syncing, per-user rules and private answers are outside this pilot.

Choose an OpenRouter model with tool calling. Ask in your own words and follow up in the thread. Rig can choose several tools as it learns more.

| Slack message | What Hoot can do |
| --- | --- |
| `@Hoot what broke in checkout over the last 30 minutes?` | Compare Sentry issues with Datadog telemetry. |
| `@Hoot which teams and projects can you see in Linear?` | Discover each independently. |
| `@Hoot what’s still open for PAS?` | List open Linear issues, including work outside projects. |
| `Can you draft a test ticket for that team?` | Use the thread context to propose a team issue. By default, the requester confirms before creation. |
| `What’s the status of ENG-42?` | Look up a specific issue. |

A text-only model can discuss shared evidence. It cannot initiate service reads. Replies address the participant under the original root. New channels default to **Mentions**. An admin can ask `@Hoot follow this channel` and confirm to enable **Smart**. In Smart mode eligible posts and replies go to OpenRouter even without a mention. Hoot decides when to join in. A Hoot admin can say `stop reading this channel` to switch to mentions only. Only Hoot admins can change a channel’s mode, in Slack and in the dashboard; other members get an admin-only answer. Upgrades preserve the existing setting. See [Slack response modes](docs/slack.md#work-in-a-shared-channel). A later question can see up to 12 prior confirmed turns from that root, within the input budget.

### Agent loop and sessions

Each question gets a fresh [Rig](https://github.com/0xPlaygrounds/rig) agent. Hoot registers only connected sources as typed Rig tools for models that support them. Rig builds the OpenRouter messages, dispatches the requested tool and sends its result back to the model. With a tool-capable model, connected Datadog sites also enable `datadog_list_alerting_monitors`. Linear tools, including the `linear_get_issue` lookup, and their guidance come from [plugins/linear/tools.ts](plugins/linear/tools.ts). The model chooses a quick answer (10 calls in 60 seconds), investigation (25 in 180 seconds) or deep dive (50 in 480 seconds) from the request. These are ceilings. Rig can answer immediately, run a batch serially or follow earlier results. See [OpenRouter limits](docs/openrouter.md) for operator settings, context checks and retry accounting. An explicit `@Hoot sentry 30m` uses the same read directly and asks the model for a summary with tools disabled. The OpenRouter setup test uses the same agent with synthetic evidence and an empty history.

Slack replies omit source lists by default. Ask for a specific link, such as `@Hoot link me to PR 42 in hoot`. For requested links and material references, the model selects an evidence ID from the current investigation. Hoot inserts the verified link inline. Earlier replies and model-written URLs cannot authorize links. Useful time windows and gaps that affect the conclusion belong in the answer. A failed lookup alone does not establish an outage. If Hoot cannot finish a request, it repeats temporary failures that are safe to repeat and otherwise posts a short notice with a run reference. A requester whose access can no longer be verified gets no reply.

Try `@Hoot investigate checkout timeouts over the last 30 minutes. Compare Sentry errors with Datadog traces and find related Linear issues.`

| Capability | Rig tools |
| --- | --- |
| GitHub | `github_list_repositories`, `github_search_code`, `github_read_file`, `github_list_commits`, `github_get_commit`, `github_compare_commits`, `github_list_commit_pull_requests`, `github_list_commit_statuses`, `github_list_issues`, `github_get_issue`, `github_search_issues`, `github_list_issue_comments`, `github_list_labels`, `github_list_milestones`, `github_list_pull_requests`, `github_get_pull_request`, `github_search_pull_requests`, `github_list_pull_request_files`, `github_list_pull_request_reviews`, `github_list_review_threads`, `github_list_checks`, `github_list_check_annotations`, `github_list_workflows`, `github_list_workflow_runs`, `github_get_workflow_run`, `github_get_workflow_run_attempt`, `github_list_workflow_jobs`, `github_get_workflow_job`, `github_list_releases`, `github_get_release`, `github_resolve_tag`, `github_list_environments`, `github_list_deployments`, `github_list_deployment_statuses` |
| Linear | `linear_list_projects`, `linear_list_teams`, `linear_get_project`, `linear_list_open_issues`, `linear_search_issue_titles`, `linear_get_issue`, `linear_create_issue`, `linear_add_comment`, `linear_update_status`, `linear_follow_issue` |
| Datadog | `datadog_list_alerting_monitors`, `datadog_list_monitors`, `datadog_get_monitor`, `datadog_search_logs`, `datadog_query_metrics`, `datadog_search_traces`, `datadog_search_events`, and `datadog_search_logs_range`, `datadog_query_metrics_range` and `datadog_search_traces_range` for a past window |
| Sentry | `sentry_list_projects`, `sentry_list_environments`, `sentry_list_issues` (fixed scope) or `sentry_list_project_issues` (all projects), `sentry_get_issue`, `sentry_search_events`, `sentry_get_stack_trace`, `sentry_list_releases`, `sentry_get_release`, `sentry_list_deploys`, and `sentry_search_events_range` and `sentry_list_releases_range` for a past window |
| Installed plugins and hosted MCP | The tools each installed plugin declares, and the tools an admin reviewed for each [hosted MCP connection](docs/installation.md#connect-a-hosted-mcp-server) enabled in the channel |
| Slack | `slack_read_channel`, `slack_read_thread`, `slack_search_messages`, `slack_set_response_mode` |
| Memory | `memory_read`. A request to change `MEMORY.md` runs with `memory_write`, `memory_append` and `memory_edit` and no other tools |
| Threads | `update_plan`, `thread_project`, `schedule_thread` |
| Skills | `load_skill` for plugin guides, `hoot_load_imported_skill` for imported MCP skills |
| Visuals | `artifact_create_html`, `artifact_render_png`, `artifact_revise`, and `image_generate` where a Hoot admin picked an image model and turned image generation on for the channel |
| Building | `wait`, and `check_run` where a Hoot admin turned quick checks on for the channel |
| Review | `independent_review` where an [independent review](docs/openrouter.md#independent-review) model other than the chat model is configured |
| Configuration | `hoot_list_connections`, `hoot_manage_connection` |

Requested mockups and diagrams are posted as images in the thread without a preview, with **Download HTML** and **Regenerate** buttons for the requester. Hoot previews one action per investigation in a private Slack message visible only to the requester. The requester uses the action or **Cancel** button in the Slack preview within ten minutes. Hoot consumes each proposal once and rechecks access before applying it. If a write times out, verify the result before making a new request. Proposals and follow-up state share the PostgreSQL queue's 24-hour retention. See [Slack setup](docs/slack.md) for response modes, channel search, connection management, mockups, diagrams and generated images.

Hoot owns permissions, sessions and delivery. The worker loads confirmed turns from PostgreSQL for the current Slack thread and rechecks the caller, audience and job scope before each model request, provider read and Slack reply. Hoot supplies the approved project, environment and service credentials. Revoking access stops the run and suppresses delivery. Rig's temporary messages and tool results are discarded when the question ends.

Each channel has one [`MEMORY.md`](docs/slack.md#channel-and-private-memory) that Hoot can update on request, after you approve the exact change it shows you. Read the plain Markdown and its recent changes in **Memory**. A private DM has its own separate document.

### Operating limits and recovery

* Plugin writes require private approval by default. Admins can [allow specific tools or all current writes in a channel](docs/slack.md#channel-write-approvals). Once a run holds content the requester did not type, a write asks again unless the tool is also excepted for that, and paid or delegated work always asks. A generic MCP call runs as a read only for a tool on an [admin-reviewed read list](packages/sdk/BUNDLES.md#trusted-mcp-reads). A server annotation alone never skips approval.
* Hoot sends admitted question text, bounded same-thread history and eligible summaries to the selected OpenRouter route. Avoid sharing secrets in Slack. Use the dedicated key's spend limit for a hard aggregate cap. The adapter requires parameter support, disables fallback and provider data collection, caps provider prices at USD 20 per million input tokens and USD 80 per million output tokens with no fixed request charge, and starts tool turns with 1,800 output tokens. One truncated planning reply per run may be retried with a larger output allowance within the same budget. Set the [effort profiles and per-request cost](docs/openrouter.md#investigation-limits) to increase exploration or final answer length. Smart decisions, retries, corrections and the reserved answer share the run allowance. A listed model can fail testing if it has no qualifying route.
* Use **Pause this channel** for one channel or **Pause Hoot** to block questions and queued delivery everywhere. The Slack listener continues to receive membership events and send setup prompts. An existing admin session can pause during a Slack outage. Resuming requires live verification. An HTTP post that already reached Slack cannot be recalled. Adding a new source keeps the selected channel active. Select **Connections → Review channel access** to share it. Approval starts fresh thread context and expires pending work. Replacing a shared credential, site or project requires activation again. A normal model-only change keeps the channel active. The shared [access policy](src/policy.rs) checks the trusted caller, channel, source and delivery scope. The same checks apply to fixed lookups and native tool calls.
* Credentials are sealed using XChaCha20-Poly1305 with fresh nonces and authenticated version metadata. Tests are session-bound and expire after five minutes or a restart. Failed tests keep the working bundle intact. To rotate a service credential, test and save its replacement in Connections, reactivate, verify a lookup, then revoke the old token.
* To change the encryption key, configure the new key as current, keep the old one as a previous key, and run `hoot rekey` to reseal stored values. Then remove the old key. Follow [Rotate the encryption key](docs/installation.md#rotate-the-encryption-key).
* Back up PostgreSQL and retain corresponding encryption keys separately. Raw queued messages and replies expire within 24 hours plus cleanup lag. Deduplication identifiers last seven days. Hoot separately encrypts confirmed shared turns in PostgreSQL for one day by default. Set `HOOT_THREAD_RETENTION_DAYS=30` for 30 days or explicitly set `0` for indefinite storage. Backups can outlive deletion. The recent model window defaults to 12 confirmed pairs (`HOOT_THREAD_TURNS`). See [installation](docs/installation.md) for restart and upgrade behavior. Protect the database and backups as sensitive. The audit trail records account IDs, run IDs, operations, policy reasons and admin actions. It does not store raw prompts or credentials. Audit rows are deleted after 180 days by default. Set `HOOT_AUDIT_RETENTION_DAYS` to 30–3650 days, or explicitly `0` to keep them indefinitely.
* Workers hold 30-second leases and renew them every 10 seconds. Slack acknowledgement follows durable admission. A verified bot echo can confirm a post if the HTTP response was lost. An ambiguous send without any receipt stays unconfirmed and is never blindly replayed. A definite rate limit can be retried. A failed Sentry lookup cannot establish service health. Unverified membership or a revoked scope suppresses delivery.
* To roll back, pause Hoot, stop workers and preserve the database. Reuse the previous binary only if its migration checksums match. Run the rollback script of each newer migration first, as [installation](docs/installation.md#rolling-back-a-migration) describes. Otherwise restore the matching backup and key into an isolated database, start the restored workspace paused and invalidate any restored queue by incrementing its scope revision before accepting traffic. Verify ownership, Slack installation, provider identities and channel before reactivation.

## Implementation map

| Responsibility | Code |
| --- | --- |
| Configuration, CLI and HTTPS server | [config.rs](src/config.rs), [main.rs](src/main.rs), [web.rs](src/web.rs) |
| Slack OIDC, ownership and sessions | [auth.rs](src/auth.rs) |
| Admin UI, model picker and credential rotation | [React components](ui/src), [static assets](assets), [settings.rs](src/settings.rs) |
| Slack delivery, membership and posting | [slack.rs](src/slack.rs), [ingress.rs](src/slack/ingress.rs) |
| Durable thread history and outbox | [queue.rs](src/queue.rs), [migrations](migrations) |
| Rig agent, typed tools and HTTP clients | [agent.rs](src/agent.rs), [tools](src/agent), [providers](src/providers) |
| Authorization, dispatch and evidence | [policy.rs](src/policy.rs), [worker.rs](src/worker.rs), [providers](src/providers) |
