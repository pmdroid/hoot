# Apps setup parity: Linear, GitHub, Datadog and Sentry

The shared renderer reads the four bundled declarations from `GET /api/apps/setup`. Each needs a bundled planner and approved broker access. An inactive entry has no setup action. Slack and OpenRouter stay in the host.

## Matrix

| Provider | Behaviour | Generated declaration | Status |
| --- | --- | --- | --- |
| Linear | OAuth app connection with refresh and write consent | `auth.ts` OAuth form reused as the first auth choice; `writes` boolean shown for OAuth | Covered |
| Linear | Read API key plus optional write key | `linear_api_key` API key choice; `writeKey` secret shown for API keys | Covered |
| Linear | Team and project discovery | `setup_teams` test operation; projects and teams are discovered per investigation by the tools | Covered |
| Linear | Existing encrypted keys and grants survive the upgrade | Auth form ids and providers are unchanged (`linear`, `linear_api_key`), so stored rows match | Covered |
| GitHub | GitHub App credentials with PEM upload | `auth.ts` installation form reused (App ID, slug, owner, PEM file field) | Covered |
| GitHub | Installation and repository access | `connect` action "Install on GitHub"; `setup_repositories` test lists repositories | Covered |
| GitHub | Optional user OAuth | `auth.ts` user OAuth form reused; `owner` text field shown for OAuth | Covered |
| GitHub | Encrypted installation binding kept | Installation form id unchanged | Covered |
| Datadog | Site selection | `site` select with the six regional sites, default US1 | Covered |
| Datadog | API key and application key, no monitor ID | `datadog_api_key` API key choice and `applicationKey` secret; no other required field | Covered |
| Datadog | Test connection against `validate_keys` | `setup_validate` test operation | Covered |
| Sentry | Token test | `sentry_token` API key choice; `setup_organizations` test | Covered |
| Sentry | All accessible projects with no manual ID | `scope` select defaults to `all`; organization is optional | Covered |
| Sentry | One project and environment from discovery | `organizations`, `projects` (searchable) and `environments` sources feed dynamic selects | Covered |
| Sentry | Automatically pick a single match | Single unfiltered first page without truncation or a next cursor | Covered |
| All | Save leaves Hoot active, new sources stay private until reviewed in Activation | Generated save never grants a channel; notice points at Activation | Covered |
| All | Rotate with confirmation | `actions.rotate.confirm` | Covered |
| All | Disconnect with confirmation | `actions.disconnect.confirm`; `POST …/disconnect` | Covered |
| All | Card shows the connected account and a problem reason | Shared connection state | Covered |
| All | Card and screen list channels using the connection, approved or pending | Shared connection state | Covered |
| Slack | Workspace onboarding | Not a plugin; built-in Slack card unchanged | Unchanged |
| OpenRouter | Model routing and catalog | Not a plugin; built-in OpenRouter card and model picker unchanged | Unchanged |


## Regression coverage

- `ui/tests/apps.spec.ts` builds the bundled manifest and exercises shared setup, denial, retest, rotation, disconnect, reconnect, file validation and discovery. `dashboard.spec.ts` covers Slack, OpenRouter and activation.
- `settings::setup::tests::pg` runs the generated routes across two instances, including broker reads against local HTTP services, single-use candidates and callback state. OAuth, credentials and grants pilots cover existing encrypted rows and channel approvals.
- `plugins/setup.test.ts` projects recorded responses through the declared setup operations.

Run `make test-ui`, `make test` and `make test-db` with a disposable PostgreSQL database.
