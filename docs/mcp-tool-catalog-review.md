# Preview a connected MCP tool catalog

On an eligible connection in **Apps**, choose **Discover tools** to inspect the
server catalog.

The admin-only `POST /api/apps/setup/{plugin}/mcp-tools/preview` route accepts
`{"schema_revision":"…"}`. It loads the same enabled shared, fixed-route,
API-key connection eligible for MCP skill review, rechecks the admin session
and connection pins throughout the request, and uses only MCP
`server/discover` and `tools/list`. The existing eligibility and modern
stateless JSON transport requirements still apply. It never calls a tool.

The response is non-cacheable and includes the complete sorted catalog with
schemas and untrusted server descriptions/annotations, plus a fingerprint
bound to the current installation and connection revisions. Page, count,
time, and byte limits fail the whole preview; an incomplete list cannot look
like a successful result. These fields are inspection data, not an approval
receipt or instructions. Nothing is stored or added to an agent or channel.

## Record an operator approval

In Apps, discover the tools and choose to include all or select individual
tools. The server's read-only hint is informational; mark a selected tool
read-only only after verifying it. Confirm the exact selection before
approving. To replace a current approval, revoke it first and discover the
latest catalog.

POST the preview fingerprint to `/api/apps/setup/{plugin}/mcp-tools/approval`
with `schema_revision`, `fingerprint`, a `selection` of `{"mode":"all"}` or
`{"mode":"subset","names":["example_tool"]}`, and an optional `read_only`
list of explicitly reviewed tools in that selection. A tool defaults to a
write classification even if its server claims it is read-only. The server
re-lists the live catalog and checks every selected name and the whole
fingerprint before recording the encrypted, exact-schema selection. A
catalog or credential change during review requires another preview.

GET the same route for the current approval summary. POST `{"id":"…"}` to
`/api/apps/setup/{plugin}/mcp-tools/revoke` before replacing an existing
approval. Installation, settings, and credential instance changes invalidate
the prior record, including disconnect and reconnect with reused revision
numbers. These admin records do not grant channel access, change Rig's tool
list, or enable execution.

## Opt a channel into read-only catalog tools

The host-only reference boundary rechecks an explicit channel opt-in, the
current approval and the exact live connection. It lists tools through
the same authenticated stateless broker client used for the read and
checks the selected tool's unchanged descriptor and strict supported
input schema. Only explicitly admin-approved reads can be called. It
validates exact arguments, rechecks permission before the call and
before returning the result, accepts only a complete response and does
not retry or continue inputs. New tools, schema drift, writes, unsupported
schemas and missing opt-in fail closed.

An admin must explicitly enable a current approval in each channel. Use
`POST /api/channels/{channel}/mcp-catalog` with
`{"approval":"<approval UUID>","enabled":true}`. GET the same route for
current opt-ins or send `enabled:false` to revoke one. There is no UI for
this pilot control. It requires an existing ordinary shared read grant
with no narrower resource selection, and the workspace and channel
network policies still apply. It is limited to fixed stateless API-key
connections and a combined 32 approved reads per channel. No existing
grant is inferred to include this authority.

Apps selects all discovered tools for review by default; admins can uncheck
individual tools, revoke the whole catalog, or disable it in a channel. New or
changed tools still require review. Only new interactive turns pin the opt-in. Scheduled, watch, and resumed
turns do not load catalog tools. Hoot retrieves up to eight matching supported MCP tools per turn through Rig
and local BM25, revalidates the approval when using the tool and before reply
delivery, and discards catalog output if the opt-in changes. Only bounded
plain-text response blocks are returned, as untrusted provider data.
Existing curated operations are unchanged. Writes are not offered.

## Regional catalog previews

A portable API-key connection can preview an MCP catalog from a site saved
in its reviewed settings when the manifest declares the exact site and
origin. Hoot rejects an unknown site, ambiguous endpoint or credential
prefix, and any attempt to fall back to another region. Regional previews
list the full catalog visible to that credential, including tools whose
names suggest side effects, but cannot approve or call those tools.
Skill import and runtime invocation still require their existing fixed
connection rules.

### Sentry and Datadog migration boundaries

The bundled providers still use curated mappings and their existing
credential paths. No bundled provider is enabled by this transport change.

- **Sentry:** Hoot's MCP wrapper uses only `find_organizations` and
  `find_projects` with `Authorization: Sentry-Bearer …`. The existing REST
  wrapper uses `Bearer …` and enforces org/project/environment at the host.
  Sentry publishes many more operations, including writes and Seer. Its
  published organization/project constraints are not evidence that every
  tool preserves Hoot's environment restriction. Keep the scoped wrapper
  until an exact provider scope and response projection are verified.
  See [Sentry's MCP tool inventory](https://github.com/getsentry/toolkit/blob/main/plugins/sentry-mcp/agents/sentry-mcp.md)
  and [credential discussion](https://blog.sentry.io/mcp-or-cli/).
- **Datadog:** Hoot's mapped `search_datadog_monitors` call uses the saved
  regional host, two approved key headers, and the existing unstable MCP
  path. Datadog now documents regional `/v1/mcp`, recommends OAuth or
  service-account tokens, and retains the older key headers for existing
  configurations. Those differences require a separately reviewed
  connection; do not silently replace the installed path or widen access.
  See [Datadog setup](https://docs.datadoghq.com/mcp_server/setup/) and
  [Datadog toolsets](https://docs.datadoghq.com/mcp_server/tools/).

The public inventories do not say which tools a particular credential
can currently see. Verify that by listing the selected authenticated
connection, rather than hard-coding either provider's global tool names.
