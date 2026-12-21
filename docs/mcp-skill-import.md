# MCP skills: admin import design spike

**State:** admin-reviewed, read-only imports. In a compatible connected app, **Discover skills**
lists static skills, then **Preview skill** shows the exact text and digest. To make it available
for read-only investigations, choose one existing read-tool prerequisite and **Approve this
snapshot**. Use **Revoke snapshot** to remove its stored body and stop further use. Approval does
not grant a channel access to that tool. Local fixtures use synthetic MCP transport and data.
Run the protocol contract with `cargo test --locked --test mcp_skill_review`.

The [MCP Skills beta extension](https://skills.extensions.modelcontextprotocol.io/specification/beta/skills)
is an optional extension of the July 2026 protocol. The existing `rmcp` dependency already
understands the skill manifest structure. Today Hoot's hosted MCP broker accepts only approved
`tools/list` and `tools/call`. The normal stateless fast path can reuse a synthetic peer that does
not prove an extension was actually advertised. Do not use it as the discovery authority or add new
methods to the model-visible allowlist.

## First supported import

Review one static UTF-8 `SKILL.md`, up to 32 KiB. The spike deliberately accepts a small
name/description frontmatter subset, not arbitrary YAML, dynamic resources, resource bundles,
nested skills or script manifests. The production slice should use a real bounded YAML parser with
duplicate-key and alias checks, or visibly retain the subset. Keep rejecting unsupported manifests;
never silently interpret only a fraction of an approved directory.

After observing both Resources and `io.modelcontextprotocol/skills` on a fresh discovery exchange,
fetch at most four pages / 64 entries. A known URI can be previewed even if not listed. Send the URI
back as an opaque resource identifier to the same authenticated server, never as a URL to fetch.
For a preview, call `skills/get` and `resources/read` for that exact URI. Require one text result,
matching raw byte length and SHA-256, and matching metadata from the actual file. Never follow
references or links in its Markdown. Cache hints cannot constitute consent or a content pin.

Any tools shown in the review must be a subset of exact **existing** read grants selected locally.
A server's frontmatter, read-only hints, skill name, and source list grant no tool permission.
Different installations can serve the same URI; retain installation identity and the full URI, not
just the name. Changing the body or any bound identity/permission changes the review receipt.

## Admin endpoint boundary

The preview uses only an enabled installed archive with one unambiguous, fixed and reviewed
MCP read endpoint, its saved shared API-key connection, and the current workspace generation.
Dynamic routes, unsaved credentials, OAuth, and stateful or SSE-only servers are not supported by
this first adapter. This limitation keeps preview independent of credential refresh, session
continuations, and the model broker. The host accepts ordinary stateless JSON and rejects redirects,
missing capabilities, prior protocol revisions, response overrun, binary and dynamic resources.
Credential changes, install changes and revoked dashboard access block subsequent reads.

The dashboard sends only the selected app and opaque resource identifier. The service returns
plaintext Markdown and the digest it verified, not the vault value or an activation token. HTTPS
authenticates the reviewed connection; the checksum binds content to server-declared bytes and is
not a signature from another authority. Preview does not itself approve or execute anything.

## Approval and runtime boundaries

- Approve requires the admin's own unexpired preview receipt, matching digest, current installed
  revision, and one existing reviewed MCP read tool. Requesters cannot submit replacement Markdown.
  Hoot stores encrypted Markdown, the receipt metadata, the selected tool/schema revision, and the
  connection pins (workspace generation, installed bundle, setup/settings, and credential revisions).
  Approval and revocation write audit events without recording the skill body or credentials.
- A new run with no write-capable plugin tools can offer the approved snapshot if it has the exact
  existing read prerequisite. Scheduled runs and already-suspended runs do not offer imported
  references. `hoot_load_imported_skill` reads only the installed snapshot from Postgres and
  revalidates the live grant, audience, and binding. It never calls MCP or changes which operations
  are active. Digest/length are checked again after decryption.
- The first slice does not checkpoint a turn that has read an imported skill. Stay read-only and
  start another request for changes. The runtime checks the snapshot before further model calls and
  after the turn completes, so a revocation or connection replacement stops the old run instead of
  reusing an obsolete context. No background refresh or remote file reads are performed.
- Current network support is stateless JSON from a fixed API-key MCP connection. OAuth, SSE-only
  servers, supporting files, nested skills, automatic refresh, and multi-tool prerequisites are not
  supported in this slice.

Local checks: `cargo test --locked --test mcp_skill_review`;
`cargo test --locked --lib imported_overlay_does_not_unlock_an_existing_shipped_guide`;
`tests/mcp-skill-approval.sql` on a disposable database after migrations; and
`ui/tests/apps.spec.ts` (the “admin approves exact MCP skill” browser scenario).

### Do not import into the existing bundle as another tool-unlocking guide

A reviewed remote skill should be a **text-only overlay**. Its selected read references prove
eligibility but must never make an operation callable. The current `Offer::active()` accepts an
operation if *any* loaded covering guide is active. Treating an external skill as a normal bundle
guide could therefore replace the installed guide that was meant to unlock that operation. Give
external overlays a separate namespace/selection record and leave method activation entirely
with the installed catalog. Reject collisions with built-in or installed skill IDs.

Use exact Hoot tool names from the same plugin and saved connection, binding each selected read
to its reviewed operation/schema revision. At offer time, intersect this set with the run’s
existing channel grants; if any named item is no longer granted, do not offer the snapshot.
At load time recheck the audience, settings/credential and install revisions, the exact channel
grants, and the approved snapshot row. Return the stored bytes only. Do not treat a cached skill
description as a receipt, or let the model pass a URL, digest, or proposed grants on load.

The installed registry cache keys on plugin ID, bundle digest and install revision. Offer lookup
reads approved overlay metadata separately from that cache. The run tracks the exact snapshots it
has loaded without adding them to its resumable checkpoint. To add approved resumptions later,
pin snapshot receipt IDs separately in durable run context and check them before executing an
approved pending action as well as before replaying any model context. Revocation cannot undo
words already shown to a model.
