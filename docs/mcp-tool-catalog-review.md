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
