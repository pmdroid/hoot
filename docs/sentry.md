# Set up Sentry

Hoot can discover all Sentry Cloud projects and environments visible to a shared token or use one approved project and environment. Choose data suitable for **everyone who can read that channel’s history**, including future members. People can see summaries in Slack without a Sentry account. Opening issue links still requires the corresponding Sentry access.

Before connecting, complete [installation](installation.md) and [Slack setup](slack.md). Sign in as a Hoot owner or admin. You can test Sentry while Hoot is paused.

`sentry_get_release` and `sentry_list_deploys` use the same token scope as `sentry_list_releases` and require no additional permission.

## Bundled plugin

Sentry discovery and investigation reads run in a bundled TypeScript plugin built into the binary from `plugins/sentry`. Keep the same tokens, connection mode, channel approvals and tool names. No reconnection is needed. Single-project connections stay restricted to their saved project and environment, and all-project connections keep live discovery.

Hoot itself verifies the project, environment, issue and event IDs, validates discovery cursors, sets every Sentry URL and time window and builds the issue links. The plugin sees only the response for one approved read and returns the fields that may be shared. Hoot passes IDs and counts to it as decimal strings, so values above 2^53 stay exact. It then checks that each ID, count, event and discovery entry matches what it verified. Release creation times are reported in UTC. Issue level, status and timestamps that are not plain words or ISO 8601 times appear as empty.

The model-facing tools are declared in `plugins/sentry/tools.ts` with the SDK: names, descriptions, examples, input schemas, capabilities and the Sentry agent instructions. The build writes them into the bundled tool manifest. Hoot offers each tool only when the channel's live grant allows it and checks every call against both the declared schema and its own argument rules. The public tool names and channel grants are unchanged.

| Tool | Offered when | Reads |
| --- | --- | --- |
| `sentry_list_projects` | Any Sentry grant | Visible projects as `org/project`, 25 per page. Pass `next_cursor` as `after` to continue. |
| `sentry_list_environments` | Any Sentry grant | Exact environment names for one discovered project. |
| `sentry_list_issues` | One project and environment | Up to five issues over 1–60 minutes. Takes `minutes` only. |
| `sentry_list_project_issues` | All accessible projects | Up to five issues for an explicit `project` and `environment` over 1–60 minutes. |
| `sentry_get_issue` | Any Sentry grant | Status, level, first and last seen times and occurrences for a numeric issue ID. |
| `sentry_search_events` | Any Sentry grant | Up to ten error events with paired issue and event IDs over 1–1,440 minutes. |
| `sentry_get_stack_trace` | Any Sentry grant | Up to 12 sanitized in-app frames for an issue ID and 32-hex event ID from the same event row. |
| `sentry_list_releases` | Any Sentry grant | Project releases created over 1–43,200 minutes. Releases are project-wide. |

Both issue lookups run the same plugin handler. The host keeps a separate gate for each, so a channel never sees both. In an all-project channel, the other reads also need `project` and, where they filter by environment, `environment`. If a channel's grant changes or is revoked after the tools were offered, the next call stops the run before anything is read, on whichever server runs it. Discovery cursors hold only page positions, so another server can continue them against the current grant.

## Add to a live channel

Connecting a new source leaves Hoot active. The new connection stays private until an admin selects **Apps → Review channel access** and adds it to the current channel. This starts fresh thread context and expires previous proposals and queued replies. Rotating a credential for the same scope preserves existing channel choices. A change to an approved scope requires another activation review.

## Automatic discovery

New connections default to **All accessible projects**. Paste a token and select **Test connection**. The test checks organization visibility. Saving checks project visibility. Issue and event permissions are checked during investigations. Approving this source shares current and future projects visible to the token. Choose a model with tools and ask `@Hoot which Sentry projects can you see?` or `@Hoot investigate checkout errors in staging`. Hoot discovers project names live and selects a project and environment for each read.

Previously saved connections keep their existing access. To expand one, open **Apps → Sentry → Manage**, select **All accessible projects**, test the saved token, save and review activation again. The token needs organization read access.

For **One project and environment**, select **Test connection**. Hoot lists the [organizations](https://docs.sentry.io/api/organizations/list-your-organizations/), [projects](https://docs.sentry.io/api/organizations/list-an-organizations-projects/) and [environments](https://docs.sentry.io/api/environments/list-a-projects-environments/) visible to that credential. Open each list in order. Hoot selects a single option only when the unfiltered list is complete. Otherwise choose from the list or load more results. Changing a selection clears dependent fields. No slug entry is required.

In single-project mode Hoot verifies one target before saving. New projects or environments do not automatically become visible in Slack. Hoot rechecks each choice on save within a bounded number of pages. Use a narrower credential if verification cannot reach your selection.

Hoot accepts 1–64 ASCII letters, digits or hyphens per field. Project and environment also accept underscores and periods, except standalone `.` and `..`. The environment `None` is reserved. The API host is fixed to `sentry.io`. Self-hosted installations are outside this pilot.

## Create a read-only credential

Use a [Sentry service account](https://docs.sentry.io/organization/service-accounts/) to restrict the credential to approved projects. A Sentry organization **Manager** or **Owner** with access to those projects can create it.

1. In Sentry, open **Organization Settings → Service Accounts → New Service Account**. Name it `Hoot`.
2. Choose **Specific projects** under **Project Access** and select the projects Hoot should see. The credential can cover all environments in those projects. Hoot filters issues and events by environment. Release metadata covers the project.
3. Under **Permissions**, set **Organization**, **Project** and **Issue & Event** to **Read**. Set every other resource to **No Access**, including any preselected defaults. Save the account.
4. Under **Access Tokens**, select **Create Token**, name the token, choose scopes and keep only `org:read`, `project:read` and `event:read`. Set an expiration and schedule rotation. Create the token and copy it while visible. Sentry shows it once.

If your organization uses [internal integrations](https://docs.sentry.io/integrations/integration-platform/internal-integration/), open **Organization Settings → Integrations → Custom Integrations**, create an internal integration with the same three [read permissions](https://docs.sentry.io/api/permissions/) and copy its token. These permissions can span the organization. Use this option only when that broader credential is acceptable.

## Connect and verify

1. In Hoot, open **Apps → Sentry → Connect**. Paste just the token into **Auth token**. A project DSN cannot authorize these reads.
2. Select **Test connection**. For a single target, Hoot verifies the [project](https://docs.sentry.io/api/projects/retrieve-a-project/) and [environment](https://docs.sentry.io/api/environments/retrieve-a-project-environment/), then requests the last minute of [issues](https://docs.sentry.io/api/events/list-an-organizations-issues/) for that exact project ID and environment. An empty result can still verify access.
3. Check the source shown, then select **Connect** within five minutes in the same session. Hoot repeats the checks and stores the token encrypted in PostgreSQL. The saved token cannot be displayed. Changing an approved project scope pauses replies for review.
4. [Set up OpenRouter](openrouter.md) if needed. Invite Hoot to the approved channel. In **Apps → Review activation**, select that channel or enter its ID and select **Verify channel**. Check the channel name, audience, model and source before selecting **Activate Hoot**.
5. In that channel, ask for the available projects and then for recent errors in a named project and environment. For single-project mode you can also send `@Hoot sentry 30m`. This is a real shared lookup and can incur OpenRouter charges. Ask for the UTC window or a specific issue link if you need it for verification. Compare with the same project, environment and time range in Sentry.

Hoot accepts a whole number from 1 to 60 followed by `m`. It reads up to five issue groups, most recently seen first, across statuses. It passes only IDs, generic error categories, counts and time bounds to the model for this lookup. Hoot builds links from verified IDs. It excludes exception messages, stack traces and raw events. The five groups are a sample. An empty window cannot establish service health.

## Rotate or change the source

For planned rotation, create a replacement token. In **Apps → Sentry → Manage**, select **Rotate credentials**. To change only the project or environment, use the saved credential and open the discovery lists. Existing saved sources still work without `org:read`, but discovery requires it. Test and save. Review activation if the scope changed. Verify a lookup before revoking the old token under **Access Tokens** in Sentry. No restart is needed. If a token may have leaked, pause Hoot and revoke the token immediately.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Access verification fails | Confirm all three scopes, project membership and token expiration. Verify Hoot can reach `sentry.io` over HTTPS. Reissue the token if its original scopes were incomplete. |
| Environment is missing | Check the environment name against the supported characters above. Verify the application has reported events with that environment. |
| Save fails after a successful test | A restart, expired test or concurrent settings change invalidates the test. Reload Apps and test again. The previous saved connection remains intact. |
| No matching issues | Use the same UTC interval and environment in Sentry. Try `@Hoot sentry 60m`. A timeout or rejected read appears as unavailable, never as a zero count. |
| An issue link is inaccessible | Confirm the viewer’s own Sentry permissions. Do not broaden the service credential to grant browser access. |

## Investigate with tools

Ask `@Hoot find checkout errors in the last hour and show the in-app stack for the latest event`. Hoot can use event and issue IDs from the search to fetch issue details and verify the event environment. It shares up to 12 in-app frames with file names, functions and line numbers. Local variables, source context and raw exception messages are excluded.

Live event searches cover 1–1,440 minutes and return up to ten error events. Live project release queries filter the first 25 releases by creation time over up to 30 days and return up to ten. Release versions apply across environments. Verify Discover and release access separately if the token can read issues but those queries fail.

## Hosted MCP discovery

Organization and project discovery use Sentry's hosted MCP endpoint at `https://mcp.sentry.dev/mcp` with the existing token sent as `Authorization: Sentry-Bearer <token>`. REST operations on `sentry.io` keep `Authorization: Bearer <token>`. Hoot's per-operation credential prefix keeps the same encrypted token field and never exposes the token to the plugin.

The reviewed tools are `find_organizations` and `find_projects` for Apps setup and the organization/project directory reads used by all-project channels. Environment discovery and all scoped issue, event, stack trace and release reads remain REST because the hosted tools use short issue/project identifiers rather than Hoot's current numeric Sentry IDs. A cursor is accepted only from the same MCP response and is bounded before reuse. Rollback reverts the plugin/approval entries and removes the `credential_prefix` maps; no stored credential changes.

## Generated Apps screen

The Sentry card and setup screen are declared in [plugins/sentry/setup.ts](https://github.com/pmdroid/hoot/blob/main/plugins/sentry/setup.ts) and drawn by the shared Apps renderer. The screen asks for a token and **All accessible projects** by default. For one project and environment, Hoot lists organizations, projects and environments from the token, so no ID is typed. Saved keys, OAuth grants and channel approvals carry over without reconnecting, because the auth choices keep their existing ids.

Until this Hoot build can run the plugin's setup reads, the generated entry is listed as unavailable and Apps keeps the screen described above. The [parity matrix](https://github.com/pmdroid/hoot/blob/main/packages/sdk/SETUP_PARITY.md) lists what remains before the built-in screen is removed.

## Investigating an earlier alert

Use the original incident time and UTC offset. Slack delivery can lag the event. For example, an event at 15:30 with offset +05:30 occurred at 10:00 UTC. Request `sentry_search_events_range` with a query and `start` of `2026-03-10T10:00:00Z` and `end` of `2026-03-10T10:15:00Z`. The start is included and the end excluded. Use whole seconds, with Z or a numeric offset. Omit `minutes`. Future bounds and intervals exceeding 24 hours are rejected. Live lookbacks still use minutes.

Match returned event and issue IDs, event timestamps and releases to the affected deployment. For `sentry_list_releases_range`, use an interval of up to 30 days. Hoot checks up to four pages of 25 releases for historical queries and reports up to ten matches by creation time. Release creation applies project-wide and does not prove deployment. The coverage fields distinguish requested bounds from observed times. A partial page scan or expired data can hide a match. If access or retention prevents investigation, report the gap and request dated evidence.
