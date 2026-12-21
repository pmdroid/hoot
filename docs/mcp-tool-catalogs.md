# MCP tool catalogs in Hoot

A provider's catalog and the tools sent to the model are different things.
The catalog is the server's list for the authenticated connection. Rig
retrieves at most eight relevant catalog tools per model request using a local
BM25 index. The model can refine its query using `hoot_find_mcp_tools`. It weights tool names above descriptions and gives rarer terms more weight. The index
does not send prompts to an embedding service. The worker still checks the
grants, credential scope, live connection, destination and normal write
approval before dispatching anything. The catalog never grants access.

The existing generic dispatcher path can use broker-observed listings. Hoot
follows matching cursors on the same MCP peer, without changing the page its
plugin requested; no partial catalog is eligible for new aliases or read
classification. In the current run, discovery can use up to 512 enumerated
entries, 16 pages and 2 MiB of listing data. The old cross-run advisory cache
is still bounded and may contain only a subset. Stable namespaced registrations
with supported schemas are retrieval-only; unrelated catalog tools are not
advertised to the model. Catalog pagination does not add a new dispatcher or
grant any already-installed app access it did not have.

## Move bundled and external connections onto this path

Keep the existing integrations working while adding an opt-in catalog mode to
the shared plugin setup. It must not be a new source of identity or network
authority. A generic configuration should let an admin select all tools
currently advertised, or a subset, without a custom wrapper per tool.

1. **Review and pin.** Introduce a common endpoint declaration in the plugin
   manifest. On connection, list tools using the reviewed credential and
   destination. Present names, access class, unsupported schemas and
   additions/removals in Apps. Review binds the exact plugin revision,
   endpoint, credential scope and tool/schema fingerprint. "Select all" means
   the current catalog; a later addition or schema change is not enabled by
   that review. Failed or incomplete enumeration is not a complete inventory.
2. **Share and execute.** Expose only the intersection of the approved catalog
   and live channel grant to the existing Rig index. A reviewed read is
   usable with a read grant alone; don't require a write grant for read access.
   A server hint by itself must not mark an imported tool read-only. Unknown
   side effects require a write grant and the normal write policy. Retain the
   approved identity, exact arguments and schema revision in durable receipts.
   Verify them again for paused approvals; never route through a stale alias.
3. **Migrate deliberately.** External hosted MCP packages should be the first
   generic connection type. Then add a catalog option to bundled plugins and
   verify each through its existing credential and scope restrictions:

   | Plugin | What remains protected during migration |
   | --- | --- |
   | Sentry | Project/environment-scoped credential and result restrictions. The existing reads use different ID formats than hosted MCP. |
   | Datadog | Exact regional endpoint, service-account read scopes and bounded telemetry projections. |
   | GitHub | Installation/repository boundaries and runtime schema headers on the same MCP connection. |
   | Linear | Team/project scope, verified requester, and any custom create previews and ambiguity selection. |
   | Exa | Separate package review and merge hold. Its current draft intentionally maps only web search. |

   Existing curated actions remain available for clients that use them.
   Full provider catalog access should be a deliberate admin choice, never a
   silent expansion of a preexisting channel grant.

## Acceptance

- Synthetic external server advertises 81 tools across two pages; a tool on
  the second page works via native Rig retrieval without exposing the other 80.
- Broad search advertises at most eight; a targeted lookup can discover a
  tool outside that initial set on the next model turn.
- Missing/revoked grants, wrong connection, incomplete pages, conflicting
  names, and a changed approved schema cannot send a provider request.
- A read-only channel can call reviewed reads but not writes. A write follows
  the normal approval policy and restores only with the identical reviewed
  target. No provider aliases are assumed equivalent until their fixtures
  verify their authorization and output scope.

## Scaffold a fixed API-key connection

Run `bunx @pmdroid/hoot init <id> --mcp-catalog` with an SDK release that includes
this template. Replace the placeholder HTTPS origin and route and set the
provider's expected API-key header in `access.ts`. The generated manifest
declares one read-only, unpinned MCP listing operation for the connection
test. No remote tool gets its own TypeScript operation or agent registration
in the bundle. The existing `--mcp` OAuth gateway template is unchanged.

The Apps catalog is the place to review the complete listing; the starter's
connection test intentionally reports a bounded sample. Catalog execution
depends on Hoot's host support for the credential and endpoint type and
requires a current approval and channel grant. Installing an updated bundle
does not silently replace the curated wrapper tools or grant access.
