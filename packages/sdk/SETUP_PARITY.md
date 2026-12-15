# Apps setup parity: Linear, GitHub, Datadog and Sentry

PAS-3918 moves the four bundled providers' Apps cards and setup screens to SDK declarations in `plugins/<id>/setup.ts`. This file records what each built-in screen does today, where the generated declaration covers it and what is still missing. Remove a built-in screen only when every row for that provider says **Covered**.

The generated entries are listed by `GET /api/apps/setup` with `active: false` until a host reader can serve their reads (the PAS-3896 broker). While an entry is inactive, the dashboard keeps the built-in card and screen of the same id, and `options`, `test` and `save` answer 409. When the broker reader serves a plugin, its entry becomes active and the generated card replaces the built-in one. The dashboard needs no change for that switch.

## Matrix

| Provider | Built-in behaviour | Generated declaration | Status |
| --- | --- | --- | --- |
| Linear | OAuth app connection with refresh and write consent | `auth.ts` OAuth form reused as the first auth choice; `writes` boolean shown for OAuth | Covered by declaration; connect runs through the existing `/api/linear/authorize` flow |
| Linear | Read API key plus optional write key | `linear_api_key` API key choice; `writeKey` secret shown for API keys | Covered |
| Linear | Team and project discovery | `setup_teams` test operation; projects and teams are discovered per investigation by the tools | Covered, needs broker reader |
| Linear | Existing encrypted keys and grants survive the upgrade | Auth form ids and providers are unchanged (`linear`, `linear_api_key`), so stored rows match | Covered |
| GitHub | GitHub App credentials with PEM upload | `auth.ts` installation form reused (App ID, slug, owner, PEM file field) | Covered |
| GitHub | Installation and repository access | `connect` action "Install on GitHub"; `setup_repositories` test lists repositories | Covered by declaration; connect needs a generic host connect route |
| GitHub | Optional user OAuth | `auth.ts` user OAuth form reused; `owner` text field shown for OAuth | Covered |
| GitHub | Encrypted installation binding kept | Installation form id unchanged | Covered |
| Datadog | Site selection | `site` select with the six regional sites, default US1 | Covered |
| Datadog | API key and application key, no monitor ID | `datadog_api_key` API key choice and `applicationKey` secret; no other required field | Covered |
| Datadog | Test connection against `validate_keys` | `setup_validate` test operation | Covered, needs broker reader |
| Sentry | Token test | `sentry_token` API key choice; `setup_organizations` test | Covered, needs broker reader |
| Sentry | All accessible projects with no manual ID | `scope` select defaults to `all`; organization is optional | Covered |
| Sentry | One project and environment from discovery | `organizations`, `projects` (searchable) and `environments` sources feed dynamic selects | Covered, needs broker reader |
| Sentry | Automatically pick a single match | Renderer lists options; the admin still picks the only one | Gap: renderer control |
| All | Save leaves Hoot active, new sources stay private until reviewed in Activation | Generated save never grants a channel; notice points at Activation | Covered |
| All | Rotate with confirmation | `actions.rotate.confirm` | Covered |
| All | Disconnect with confirmation | `actions.disconnect.confirm`; `POST …/disconnect` | Covered for values and API keys; OAuth grants and GitHub installations keep their own disconnect flow |
| All | Card shows the connected account and a problem reason | Not in the PAS-3916 `Plugin` state | Gap: host field |
| All | Card and screen list channels using the connection, approved or pending | Not in the PAS-3916 `Plugin` state | Gap: host field |
| Slack | Workspace onboarding | Not a plugin; built-in Slack card unchanged | Unchanged |
| OpenRouter | Model routing and catalog | Not a plugin; built-in OpenRouter card and model picker unchanged | Unchanged |

## Missing reusable pieces

These block removing the built-in screens. None is provider specific.

1. **Host reader.** The broker from PAS-3896 must implement `Reads::serves` and `Reads::read` for bundled plugins so option sources and tests return data. Until then every entry is inactive.
2. **Generic connect route.** `POST /api/apps/setup/{plugin}/connect` should start the OAuth or App installation flow for any auth choice of kind `oauth` or `githubApp`, reusing the callback URLs and grant storage of `/api/linear/authorize` and `/api/github/authorize`. The renderer already calls it.
3. **Account, problem and channel state.** `Plugin` should carry the connected account label, a plain-text problem and the channels using the connection with their review state. The renderer showed them before PAS-3916 and dropped them to match the host.
4. **Single-option auto-select.** A dynamic select that receives exactly one option and no cursor should select it, matching the built-in Sentry screen.

## Regression check

`ui/tests/apps.spec.ts` sets up the fixture-only `sample_agent` plugin end to end (dynamic options, test, save, rotate, disconnect) with no frontend registration, and checks that inactive entries keep the built-in card. `plugins/setup.test.ts` replays recorded responses through each provider's `setup_*` planner operations.
