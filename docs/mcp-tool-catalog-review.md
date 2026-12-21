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
