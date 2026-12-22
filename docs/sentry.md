# Connect Sentry

Hoot reads Sentry through a native MCP connection to Sentry's hosted MCP
server. It is no longer a bundled plugin. An administrator sets the connection
up once as a shared system account, reviews its tools and approves them per
channel. Everyone in an approved channel sees answers built from what that
account can read, so give it only the organizations and projects that suit
**everyone who can read the channel's history**.

## Set it up

1. Create a Sentry token for a dedicated service account, for example an
   internal integration. Give it read scopes only, such as `org:read`,
   `project:read` and `event:read`, unless you plan to approve write tools.
   See Sentry's [hosted MCP token authentication](https://github.com/getsentry/toolkit#remote-with-an-explicit-sentry-token).
2. In **Apps → Connections → Add connection → MCP server**, choose **Sentry**.
   The starter uses `https://mcp.sentry.dev/mcp`. Choose **Sentry API token**
   and paste the token alone: Hoot sends it as
   `Authorization: Sentry-Bearer <token>`, the header Sentry documents for
   remote token access. Save.
3. Select **Discover tools** and review the list the server returns. Include
   only the reads the team needs and mark each read-only after checking that it
   cannot change anything. Sentry's AI search tools need an LLM provider on
   Sentry's side and may be missing or fail without one.
4. Open **Tools & access → Hosted MCP reads** in each channel and enable the
   connection there. If outbound traffic is restricted, allow the server's
   origin in the network settings.

To keep the server itself narrow, Sentry also serves organization- and
project-scoped URLs such as `https://mcp.sentry.dev/mcp/<org>/<project>`, and
a `skills` query parameter that limits the tool groups it offers. Use a
**Custom MCP server** for such a URL, with an `Authorization` header whose
value is `Sentry-Bearer <token>`. Check Sentry's own documentation for the
current URL forms and skill names before relying on them.

## Scope it to one project and environment

Pin the arguments in the connection policy, as described in
[Native MCP connection policy](https://github.com/pmdroid/hoot/blob/main/docs/native-mcp-policy.md). For example, to keep
issue searches in one project and environment and cap the size of what reaches
the model:

```json
{
  "tools": {
    "search_issues": {
      "arguments": [
        { "pointer": "/organizationSlug", "required": true, "one_of": ["example-org"] },
        { "pointer": "/projectSlug", "required": true, "one_of": ["web"] },
        { "pointer": "/environment", "one_of": ["production"] }
      ]
    },
    "*": { "result": { "reject_binary": true, "max_text_bytes": 16000 } }
  }
}
```

Add a rule for every approved tool that takes an organization, project or
environment, using the argument names that tool's schema shows after
discovery. A tool you leave out of the approval is never offered.

## Writes

Sentry tools that change data run as the shared account, never as the person
who asked. They go through the channel's write policy and a confirmation card
like other native MCP writes. Leave them out of the approval unless the team
needs them, and give the token the matching write scopes only then.

## What changed from the bundled plugin

The bundled plugin is gone, along with its `@Hoot sentry 30m` shortcut for
text-only models. Hoot no longer rewrites Sentry results itself: it does not
replace issue titles with fixed categories, redact file and function names in
stack traces, build its own issue links or bound time windows. Use the
connection policy to drop fields and limit result size, and a narrow token and
scoped URL to limit what the account can see.

An upgraded installation keeps the old Sentry token, scope and channel grants
in its database until an administrator removes them. Nothing in Hoot uses
them, and Hoot does not copy them into the native connection.
