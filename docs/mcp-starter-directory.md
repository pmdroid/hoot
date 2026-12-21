# Maintaining the MCP starter directory

The Apps directory loads `ui/src/mcp-starters.json` as data and validates it
with `ui/src/mcp-directory.ts`. It provides reviewed form
presets, not installed plugins. The five starters use the same connection
form as a custom server. Selecting an entry never opens a connection,
registers an OAuth app, grants channel access, or approves a tool.

## Add or revise an entry

1. Verify the Streamable HTTP endpoint and auth methods in current
   first-party documentation. Add a stable ID, display name, short plain-text
   description, docs link, and exact HTTPS endpoint options. Use an explicit
   regional list where applicable; do not construct provider hosts from an
   arbitrary region string.
2. Describe authentication as a choice of no auth, headers, or OAuth.
   Specify each header's display label, HTTP name, and optional fixed prefix.
   The first listed method should be one the current host can actually set
   up. Do not store tokens, header values, client secrets, callback URLs,
   preselected scopes, or automatic registration instructions in the
   directory. OAuth requires an administrator-configured application
   supported by that provider; provider support isn't proof that Hoot's
   callback and client are registered.
3. Prefer the generic MCP icon. If using a provider mark, review its brand
   guidelines and check in a bounded static path and hex color like the
   existing app icons. No raw SVG documents, external icon URLs, CSS,
   vendor scripts, or redirects. Render the path only as an SVG path
   attribute. Treat imported names and descriptions as plain text.
4. Update the explicit ID and destination tests in
   `ui/tests/mcp-directory.spec.ts`. Run the dashboard type check and
   Playwright directory tests. Independently verify any newly supported
   authentication flow with an authorized test connection if feasible.

Treat any larger imported provider listing as untrusted suggestions until
validated and reviewed. A trusted starter does not grant network authority.
Persist a tested connection's actual endpoint and encrypted credentials
separately; changing endpoint or credentials invalidates prior review.
Tool schemas and names come from the connected server, not the directory.
The Datadog starter uses the site endpoint without toolset query parameters
or non-auth headers. Hoot discovers the default catalog returned for that
connection, not every optional Datadog toolset.
Existing catalog approval and channel access checks still apply.

## Starter sources

- Linear: [MCP documentation](https://linear.app/docs/mcp) and [brand guide](https://linear.app/brand).
- Datadog: [MCP site URLs and authentication](https://docs.datadoghq.com/mcp_server/setup/) and [press kit](https://www.datadoghq.com/about/resources/). Its docs direct agent platform vendors adding directory entries to Technology Partner Signup; verify distribution requirements before publishing outside internal testing.
- Sentry: [Hosted MCP token authentication](https://github.com/getsentry/toolkit#remote-with-an-explicit-sentry-token) and [brand assets](https://sentry.io/branding/).
- GitHub: [Remote server configuration](https://github.com/github/github-mcp-server/blob/main/docs/server-configuration.md), [PAT and OAuth setup](https://docs.github.com/en/copilot/how-tos/copilot-in-your-ide/customize-copilot/extend-copilot-with-tools-and-context/set-up-the-github-mcp-server), and [logo guidelines](https://brand.github.com/foundations/logo).
- Exa: [MCP setup](https://exa.ai/mcp) and [brand guide](https://exa.ai/brand).

## Native OAuth app setup

When the Hoot server exposes OAuth app settings, open **Connections → Add connection → MCP server → Manage MCP OAuth apps**. Register a public client at the provider using the redirect URI shown by Hoot, then enter the exact MCP resource URL, provider endpoints, public client ID, and minimum requested scopes. Hoot only offers that registration on a connection for the same resource URL. Select **Authorize with OAuth** on the saved connection and complete consent at the provider.

Registration is not authorization, and authorization is not catalog approval. An authorized connection may preview tools, but does not make tools callable or grant channel access. This flow does not store a refresh token; authorize again after the short-lived credential expires.

## Review a native server’s tool catalog

Use **Discover tools** to preview the current list. **Review catalog** lets a workspace administrator review up to the full discovered catalog or choose a subset. Mark a tool read-only only after independently verifying that it cannot change state. Discovery results and provider hints do not classify tools or grant access. Confirm the review to save it against the displayed catalog fingerprint.

Catalog review is not a channel grant and does not make tools callable. To remove an approval, open **Review catalog** and confirm revocation. You can revoke without contacting the provider. If the catalog or connection changed, discover the tools again before approving.

## Enable reviewed reads in a channel

An administrator can open the channel’s **Tools & access → Native MCP reads**, choose one reviewed shared-header or keyless connection, and explicitly enable reads. Personal OAuth connections and catalogs without verified read-only tools are not eligible. Existing workspace and channel network restrictions still apply. To change the server, disable the existing grant first. Disabling does not delete the connection or its separate catalog approval.
