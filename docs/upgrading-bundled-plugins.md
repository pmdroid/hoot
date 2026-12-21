# Upgrading past the bundled GitHub, Sentry, Datadog and Linear plugins

Hoot no longer compiles in the GitHub, Sentry, Datadog and Linear plugins.
Each one is replaced by the matching native MCP starter under
**Apps → Connections → Add connection → MCP server**. Plugins stay for
integrations that have no MCP server, such as Paws notifications and cloud
agents.

The upgrade does not move anything for you. Hoot does not copy credentials,
channel grants or settings from an old plugin into a native connection, and
it does not delete anything until an admin chooses **Uninstall**.

## What changes on upgrade

When a Hoot binary starts and finds an enabled installation of a bundled
plugin that it no longer contains, it:

- starts normally instead of refusing to load the registry;
- disables that installation and records a `retire` entry by `system` in the
  plugin history, starting a new installation epoch;
- keeps every stored row for it: credentials, settings, plugin grants,
  OAuth client settings and channel grants.

After that:

- The plugin's tools are never offered to the model, and it cannot be
  enabled again from the dashboard.
- Queued or running work that was pinned to the plugin stops at its next
  check, the same way it would if an admin had disabled the plugin. It is not
  retried.
- When a request in a channel that had the plugin would have used it, the
  model is told that the integration moved to a native MCP connection that a
  Hoot admin can add in **Connections**. An explicit request for the
  integration by name gets this short reply in Slack: "GitHub moved to a
  native MCP connection. A Hoot admin can add it in Connections."
- **Apps → Connections** lists the old installation under **Replaced
  integrations** as **Replaced by native MCP**. It shows which channels
  approved it and whether saved credentials are still stored, with an
  **Add GitHub connection** (or Sentry, Datadog, Linear) button that opens
  the MCP form with that starter selected, a link to the provider's MCP setup
  guide and an **Uninstall** button.

An embedded installation that is missing from the binary and has no native
replacement is handled the same way and listed as **No longer included**.

Replacing a bundle with a native connection is a change of identity and
scope. Review [the cutover checklist](native-mcp-cutover.md) and test the
replacement in staging before you upgrade production.

## Set up the native replacement

Create each connection as a system account: a dedicated bot, service account
or app credential whose access is safe for everyone in the channels you
share it with. Native connections read and write as that shared account,
never as the person who asked (see
[Identity](native-mcp-cutover.md#identity-system-accounts-by-default)).

1. Open **Apps → Connections → Replaced integrations** and choose **Add …
   connection**, or **Add connection → MCP server** and pick the starter.
2. Follow the provider's setup guide for the credential:

   | Old plugin | Starter | Endpoint | Provider guide |
   | --- | --- | --- | --- |
   | GitHub | `github` | `https://api.githubcopilot.com/mcp/` | [GitHub MCP server configuration](https://github.com/github/github-mcp-server/blob/main/docs/server-configuration.md) |
   | Sentry | `sentry` | `https://mcp.sentry.dev/mcp` | [Sentry MCP with a token](https://github.com/getsentry/toolkit#remote-with-an-explicit-sentry-token) |
   | Datadog | `datadog` | the endpoint for your Datadog site | [Datadog MCP setup](https://docs.datadoghq.com/mcp_server/setup/) |
   | Linear | `linear` | `https://mcp.linear.app/mcp` | [Linear MCP](https://linear.app/docs/mcp) |

   Use a new credential made for the native server. Do not reuse a key by
   copying it out of the old plugin; Hoot never shows stored values.
3. Discover the tools, include only the ones the channel needs and mark the
   reads, as [the catalog review guide](mcp-tool-catalog-review.md)
   describes.
4. Add the connection policy (next section) before **Save tool access**.
5. Under the channel's native grant, share the connection with the channels
   that used the old plugin. **Replaced integrations** lists them. Leave
   **Allow approved writes** off until the staged write and denial tests
   pass, and save a channel write policy first if each write should be
   confirmed.

See [the starter directory notes](mcp-starter-directory.md) and
[the hosted MCP smoke test](try-hosted-mcp.md) for authentication options
and OAuth apps.

## Recreate repository, project and environment scoping

The old plugins enforced scope and safety checks in code. On a native
connection, express them as a [connection policy](native-mcp-policy.md) on
the approval, then test each denial in staging. Use the tool and argument
names from the catalog you reviewed.

- **GitHub repository pinning.** Pin `owner` and `repo` with `required` and
  `one_of`, as in the
  [repository pinning example](native-mcp-policy.md#examples). Add `deny`
  patterns on file-path arguments for credential files and `.git`, and set
  `reject_binary` and `max_text_bytes` on file reads.
- **Sentry project and environment.** Pin the organization, project and
  environment arguments of each query tool with `one_of`.
- **Datadog redaction.** Use `drop` on log and trace results to release
  metadata without message bodies or attributes, and `max_text_bytes` to
  bound large reads.
- **Linear team or project.** Pin the team or project arguments of the tools
  you approve with `one_of`.

A policy cannot widen what the credential allows, so keep the credential
itself as narrow as the policy. It also does not parse provider query
languages; see
[What a policy does not do](native-mcp-policy.md#what-a-policy-does-not-do).

## Uninstall the old plugin

When the native connection works, choose **Uninstall** on the old
installation under **Replaced integrations** and confirm. This requires the
Apps write role. In one transaction, Hoot:

- deletes the plugin's stored credentials (including its saved settings
  secret), plugin settings, plugin grants, OAuth client settings, pending
  OAuth state, setup candidates, its workspace connection credential and its
  channel grants;
- writes an audit entry with the number of deleted rows;
- marks the installation removed in the plugin history.

It keeps the plugin history, the audit log and write receipts. It does not
touch native MCP connections, other plugins, or a person's own Linear link
used when an issue is assigned to an agent. Older releases may also have left
provider settings in workspace columns; uninstall does not change those.

If the installation changed since the page loaded, Uninstall answers that it
changed; refresh **Connections** and try again.

## Rolling back

An older binary that still contains the plugin starts normally, but the
installation stays disabled. To use it again after a rollback, run
`hoot plugins` (see [Upgrading to the runtime registry](installation.md#upgrading-to-the-runtime-registry))
with a change such as
`{"action": "enable", "plugin": "github", "expected": 2, "actor": "you@example.com"}`,
using the revision from `plugin_installations`, then review its channel
access. After Uninstall the credentials are gone; connect
the plugin again from scratch on the older binary.
