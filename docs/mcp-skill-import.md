# MCP skills: admin import design spike

**State:** admin-only read preview. On eligible connected Apps, **Discover skills** can list and
preview content. Hoot does not persist approval or make these instructions available to a model.
Local fixtures use a synthetic MCP transport. Run the protocol contract with
`cargo test --locked --test mcp_skill_review`.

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
not a signature from another authority. Preview has no approve or execute action.

## Approval and runtime follow-up

1. **Expand transport deliberately.** The admin-only
   `POST /api/apps/setup/{plugin}/mcp-skills/list` and
   `POST /api/apps/setup/{plugin}/mcp-skills/preview` routes require the existing dashboard write
   session and CSRF. Any OAuth or SSE support must reuse the same previously reviewed destination,
   preserve current credential scope, and revalidate the same installation before every call. Do
   not widen the model-visible tool broker or offer approval based on an unsupported manifest.
2. **Approve and cancel.** Admin preview displays provenance, text/digest, and the selected existing
   exact read grants, with **Approve snapshot** and **Cancel**. Persist a short-lived server-owned
   preview receipt so an approval request cannot substitute altered text, tool grants, or resource
   identities. Use `POST /api/apps/setup/{plugin}/mcp-skills/approve` with the opaque receipt and
   selected read grants. In one transaction, recheck generation, installation and bundle digest,
   settings and credential revisions, current grant/capability allowlist, and receipt actor/state.
   Store digest, Markdown, scope, approver and identity as an immutable snapshot. Use a fresh
   migration number agreed at integration (at least 0064); no schema is introduced here.
3. **Read and revoke.** Add `DELETE /api/apps/setup/{plugin}/mcp-skills/{snapshot}` for an exact
   snapshot with revocation/audit. An eligible Hoot run may load only the approved stored text
   through its existing guide mechanism; no runtime MCP fetch or refresh. Recheck snapshot and
   channel grants immediately before loading, including after resumptions. Disconnect, credential
   replacement, generation/installation change and tool/grant revision must invalidate old
   snapshots. Refresh is a new explicit admin preview with content and grant diff, not auto-approval.

The spike verifies manifest negotiation, bounded read-only RPC shapes, independent identities,
pre-read refusal for unsupported resources, exact text integrity and local grant/revision binding.
The review remains unproven against an external MCP server. There is no production persistence,
runtime activation, or revocation across running agents.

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

The installed registry cache currently keys only on plugin ID, bundle digest and install revision.
Read overlay eligibility and its distinct snapshot revision outside that cache. Record snapshot
receipt IDs separately in the run’s pinned context. Recheck the exact receipts before each resumed
model round and tool dispatch; if a loaded overlay was revoked or replaced, end the old context
rather than replaying its text into another turn. Revocation cannot undo words already shown to a
model. It can prevent a later invocation or resume from using that obsolete context.

Before enabling overlays, test an exact approve → new run → load → revoke → resume loop on
Postgres, a duplicate same-URI skill from another connection, a key rotation, and a remote guide
that names an existing read tool before any shipped guide is loaded (it must not unlock the read).
