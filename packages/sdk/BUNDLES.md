# Author a portable HTTP plugin

Use Bun 1.3.14 and the same exact SDK release for scaffolding and builds.
The CLI executes the author's TypeScript with local privileges. Build only
reviewed sources in a clean environment without secrets. For SDK 0.1.2 run

```sh
bunx @pmdroid/hoot@0.1.2 init queue
cd plugins/queue
npm install --ignore-scripts
bunx @pmdroid/hoot test
bunx @pmdroid/hoot build
```

Commit the lockfile. On other builders use `npm ci --ignore-scripts`.
The scaffold pins the SDK as a development dependency. Replace the example
origin and adapt the files below. The example uses fixture responses only.

| File                     | Contract                                                                                                                                                   |
| ------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| index.ts                 | Default `defineHttpPlugin` planner and response projections. Use only the SDK root and relative TypeScript modules under the plugin.                       |
| access.ts                | Default `defineAccess` with HTTPS origins, credential placement and read/write operations. OAuth endpoints, PKCE and scopes live here.                     |
| setup.ts                 | Default `defineSetup` with matching credential fields, plain setup instructions and read-only tests and option sources.                                    |
| tools.ts                 | Default `definePlugin` containing `defineTools`, input and output schemas, examples, capabilities, instructions and explicit `defineSkill` declarations.   |
| SKILL.md and skills/*.md | One required default and optional specialists. Each names a subset of the plugin's tools.                                                                  |
| responses.json           | Array of operation, args, response and expected output. Test runs the bundled planner twice per case and checks the schemas and projection.                |
| icon.rgba                | Optional 64 × 64 raw RGBA8 pixels in row order, with no headers, metadata or scripts. The dashboard uses these pixels when setup.ts omits its inline icon. |

Keep secrets, filesystem reads, timestamps, random values and environment
variables out of declarations, source, examples and Markdown. The CLI
packages explicit declarations and bundled code. It cannot detect arbitrary
secrets hardcoded in those inputs. Review the resulting files before signing.
A request for access still requires host approval, live grants, destination
checks and requester confirmation for writes. Loading grants no access.

## Archive v1

`plugin.hoot` is a flat UTF-8 JSON file map capped at 2 MiB. No filesystem
extraction, compression, links or extra entries. Use compact JSON without a
trailing newline, recursively sorted object keys and declared array order.
Use ASCII identifiers and numbers that round-trip identically through
JavaScript and serde_json. The native reader rejects noncanonical encodings.

- `manifest.json` is an object containing format 1, plugin id, numeric
  major.minor.patch package version, entry `plugin.js`, runtime ABI range
  `>=1 <2`, exact sdk version, hashes, tools, setup, access and skills.
  The latter four are the single-provider toolManifest v2, setupManifest v1,
  accessManifest v1 and buildSkills v1 objects. Skills include the resolved
  Markdown bodies and per-guide hashes. The tool revision uses the SDK's
  pretty JSON with a final newline. The skill revision uses the original
  buildSkills metadata field order.
- `plugin.js` is the minified self-contained QuickJS script as a string.
- Optional `icon.rgba` is standard padded base64. The hashes map covers
  the UTF-8 script and decoded icon by filename using lowercase SHA-256.

Pin SHA-256 of **all archive bytes**, including the setup and skill revisions.
Any content change requires a new digest and release. A worker must support
ABI 1, SDK 0.1.x and every nested manifest version. During rolling upgrades
keep the old digest available until eligible workers can serve the new one.
To upgrade, pin the new SDK, refresh the lockfile, check its
schema versions, bump the plugin version and repeat the fixture and native
checks. A new ABI or incompatible schema requires worker support first.

## Sign and publish

Sign the reviewed bytes with an external Ed25519 key. Keep the private key
outside the build environment. Distribute the trusted public key independently.
For example, on a signing machine with OpenSSL 3 run

```sh
openssl pkey -in "$SIGNING_KEY" -pubout -outform DER -out public.der
openssl pkeyutl -sign -inkey "$SIGNING_KEY" -rawin -in plugin.hoot -out plugin.hoot.sig
hoot check-bundle plugin.hoot public.der plugin.hoot.sig
```

On a worker with only Hoot, use the same check or
`hoot check-bundle plugin.hoot "$TRUSTED_SHA256"` with an independently
reviewed digest. A locally computed checksum alone cannot establish trust.
Both commands validate before loading the entry in bounded QuickJS and print
the archive digest. They do not install, issue requests or enable a plugin.
Keep reviewing code and destinations for every release, including changes to skill text.

The Apps review screen lists, in full, every text of the package that reaches
the model: the provider name, description and instructions, each tool's
description, argument schema and result schema, and each skill's index line and
guide. On an update or rollback each item is marked changed, added or removed
against the installed version, with the previous text beside the proposed one.
A write's confirmation card is written by Hoot from the call's arguments, not
from the plugin's `presentation` or `summary` text, which Hoot shows at most as a
labelled, unverified note.

Set a unique npm name and keep the scaffold's files allowlist. Add
`plugin.hoot.sig` to it for signed releases. Inspect the tarball, then
publish that tarball and attach the identical files to a release.

```sh
tarball=$(npm pack --ignore-scripts --silent)
tar -tzf "$tarball"
tar -xOf "$tarball" package/plugin.hoot | cmp - plugin.hoot
npm publish --ignore-scripts --access public "$tarball"
gh release create v1.0.0 plugin.hoot plugin.hoot.sig --generate-notes
```

The consumer needs only the prebuilt archive and an external trust anchor.
Never run installation scripts to obtain a planner.

### How a Hoot deployment checks the signature

An operator can pin your public key for the publisher name your releases
install under. Hoot then verifies `plugin.hoot.sig` against the exact bytes
of `plugin.hoot` on every install and update, and refuses the archive when
the check fails or the signature is missing. Send operators the base64
encoding of `public.der` and its SHA-256 fingerprint over a channel they
already trust, not inside the package.

```sh
base64 -w0 public.der
sha256sum public.der
```

- **npm.** Hoot reads `plugin.hoot.sig` from the same tarball as
  `plugin.hoot`. Keep both in the files allowlist. The publisher name is
  `npm:` followed by the package name, for example `npm:@acme/hoot-queue`.
- **Local upload and `hoot plugins`.** The admin supplies `plugin.hoot.sig`
  beside the archive, so publish it wherever you publish `plugin.hoot`.
- **Release assets.** Attach `plugin.hoot.sig` to the release as shown above.
  Hoot does not read that asset from a release yet, so a deployment that
  requires your signature installs the release as a local upload with both
  files.

The signature must be the raw 64-byte Ed25519 signature that the OpenSSL
command above writes, not a PEM or base64 wrapping. Sign the archive you
publish. For an archive with a configurable destination, the admin's choice
is applied after the check, so the signature of the published file stays
valid. Once a deployment has installed a signed release of your plugin it
stops accepting unsigned ones, so keep signing every release. To rotate the
key, give operators the new public key before the first release signed
with it. They can trust both keys during the changeover.

## Running isolated plugins

Use the same Hoot binary for the service and its children on each replica.
Run as an unprivileged user on little-endian Linux x86-64 or arm64 with
[close_range](https://man7.org/linux/man-pages/man2/close_range.2.html)
(Linux 5.9 or later), [seccomp filters](https://docs.kernel.org/userspace-api/seccomp_filter.html),
resource limits, procfs and permission to execute /proc/self/exe.
Allow process creation by the service and budget four additional processes per
instance. Test the deployment under the service account and container profile
with the pinned check-bundle command above. Unsupported platforms or failed
sandbox setup reject execution, including embedded planner and schema checks.
This can prevent startup. There is no in-process fallback. The service process
itself never evaluates JavaScript: the engine is compiled into the child's
entry point only and runs after the sandbox is installed.

The parent verifies archive bytes against the PostgreSQL pin and loads
reviewed Markdown as data. Each registration, ECMAScript check and planner
step starts a fresh child. The child starts before service configuration or
Tokio, with a single thread, an empty environment, two private pipes and
discarded stderr. It applies every isolation layer below before reading
input. It can use memory, clocks, randomness, synchronization, signal
handling, pipe I/O and exit. It cannot open files, create sockets or
processes, execute another program or map executable memory.

### Isolation layers

The child is jailed in layers, so that one layer failing does not leave
plugin code with access to the host. These always apply. A child that cannot
set one of them up exits before it reads input:

- The kernel kills the child when the service thread that started it goes
  away. The child is not dumpable, so it leaves no core file and other
  processes of the service account cannot attach to it.
- Every descriptor except the two pipes and stderr is closed, and the child
  can never gain privileges.
- The child holds no capabilities.
- Resource limits: 256 MiB of address space, two CPU seconds, no new
  descriptors, no file growth and no core file.
- A syscall filter that allows 15 calls and answers every other call with an
  error. Memory can be mapped readable and writable but never executable,
  reads are limited to the request pipe, and writes to the reply pipe and
  the discarded stderr. A call made for another architecture ends the child.

These apply wherever the host offers them, and are set up before the filter:

| Layer                            | Needs                                                                                        | What it adds                                                                                                                                                                                     |
| -------------------------------- | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `landlock`                       | [Landlock](https://docs.kernel.org/userspace-api/landlock.html), Linux 5.13                  | Denies every file and directory access. From Landlock ABI 4 (Linux 6.7) it also denies TCP bind and connect, and from ABI 6 (Linux 6.12) abstract Unix sockets and signals that leave the child. |
| `user_namespace`                 | Unprivileged [user namespaces](https://man7.org/linux/man-pages/man7/user_namespaces.7.html) | The child is in its own user namespace with no user or group mapped. Privileges count per user namespace, so nothing the child could hold there applies to the host.                             |
| `network_namespace`              | A user namespace, or a privileged service                                                    | The child's only network interface is a loopback that is down.                                                                                                                                   |
| `ipc_namespace`, `uts_namespace` | A user namespace, or a privileged service                                                    | The child shares no System V IPC, POSIX message queues or host name with the host.                                                                                                               |
| `exec_lock`                      | Linux 6.3                                                                                    | The kernel itself refuses memory that is both writable and executable, and refuses to make existing memory executable. It cannot be switched off again.                                          |

A layer is left out only when the host says that it does not offer it: the
kernel was built without it or is too old, Landlock is switched off at boot,
or the host or its container profile refuses new namespaces to unprivileged
processes or has reached its namespace limit. The child then runs with the
remaining layers. Any other failure while setting up a layer makes the child
exit before it reads input, and the step fails. No setting turns a layer
off, and there is no setting yet that makes a missing layer fatal.

To see which layers a host applies, run `hoot check`. It starts one jailed
child that runs no plugin code and prints its answer, for example:

```text
Plugin worker isolation: seccomp, landlock (ABI 7), user_namespace, network_namespace, ipc_namespace, uts_namespace, exec_lock.
Plugin worker isolation: seccomp, landlock (ABI 4), exec_lock; not available on this host: user_namespace, network_namespace, ipc_namespace, uts_namespace.
```

`hoot serve` logs the outcome once at startup as the `plugin.isolation`
event and names any missing layer. Check it on every replica, under the
service account and container profile that production uses. Namespaces
need the same host settings as the
[mockup renderer](https://github.com/pmdroid/hoot/blob/main/docs/slack.md#mockups-and-diagrams):
Docker's default seccomp profile refuses them, and so does a systemd unit
that sets `RestrictNamespaces`. Where AppArmor restricts unprivileged user
namespaces, as Ubuntu 24.04 does by default, the child can get its user
namespace without privileges in it, and the other three namespaces are
then reported as missing.

Protocol v1 uses one request and one reply per process. The header has a
version byte, operation byte (1 for execution, 2 for registration, 3 for an
isolation report), then two big-endian unsigned 32-bit lengths for UTF-8
source and JSON input (up to 2 MiB each). The two payloads follow, then EOF.
Registration has zero input bytes. An isolation report has zero source and
input bytes, runs no plugin code and replies with the layers the child
applied. A reply contains version and status bytes followed by at
most 256 KiB of JSON on success and EOF. Status 0 means success, 1 invalid
output, 2 timeout and 3 exception. The host checks exit status, framing and
result shape. Diagnostics omit payloads and exception text.

QuickJS gets a 32 MiB heap, 512 KiB stack and one-second interrupt deadline.
Each process has 256 MiB of address space and two CPU seconds. The parent
kills and waits for failed, canceled or stalled planner children with a
three-second wall deadline. The kernel [kills children on parent thread loss](https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html).
Drain active jobs before stopping a replica. Another host can reclaim expired
reads using the pinned revision without a shared filesystem. A started write
receipt stays consumed even if the outcome is unknown. Reconcile such writes
against the service before authorizing a new action.

Treat even a compromised engine's replies as untrusted. Only the parent
can check a lease, select the granted connection, authorize a destination,
attach credentials, consume approval or audit a write. It rechecks scope
after planner replies. Only scoped results return to a new child. Isolation
cannot guarantee honest summaries or prevent misuse of data within an
approved operation. Review grants, schemas and outbound destinations.
The kernel, host binary, loader, database and build pipeline are trusted.
The sandbox does not cover kernel exploits, timing channels or author-side
Bun builds. The optional layers narrow what a flaw in one layer would
expose. They do not change what is trusted, so keep the kernel patched.
Never build uploaded TypeScript on a service host.

### Link labels

Hoot labels the links in a Slack reply from reviewed data. It never calls a
bundle to label a link, and a planner returns only the link itself.

For reads on a reviewed shared API-key connection, the host approval lists
each link shape those reads may return, a label for it and the form of every
value: a host name label, a canonical positive number or a plain name. Hoot
matches the exact link text against those shapes without decoding it. Scope
values in the link must equal the channel's live read grant, unless that
grant covers all resources. Any other link under the reviewed domain stays
plain text, and so does every such link when the channel has no live read
grant for the plugin. These labels use only ASCII letters, digits, spaces and
`#._-` and are at most 100 bytes. A new link shape or label is a host change
that needs review.

A shared `connection` declaration carries its own reviewed `citations` and
`labels` templates, which the host fills in the same way. Its `patterns` are
ECMAScript, so each pattern check runs in a fresh child like any other
ECMAScript check.

## Hosted MCP servers

To connect a Streamable HTTP server, run
`bunx @pmdroid/hoot init mygateway --mcp`. This creates a listing-only
plugin with OAuth and PKCE. Follow [gateway setup](#connect-an-mcp-gateway)
and keep `http.mcp` in the generated access file. For a fixed endpoint
such as `/mcp`, remove the gateway setup field and `routeFields`, and update
the OAuth resource to match the provider's requirements.

Declare operations in `access.ts` under the reviewed HTTPS origin.

```ts
const api = "https://mcp.example.com";
const operations = {
  list: http.mcp("read", api, "/mcp"),
  lookup: http.mcp("read", api, "/mcp", { mcpTool: "lookup_ticket" }),
  create: http.mcp("write", api, "/mcp", { mcpTool: "create_ticket" }),
};
```

Use `mcp.listTools()` for the first page and `mcp.listTools(nextCursor)` for
subsequent pages. Only follow cursors returned by the same server. Plan
`mcp.callTool("lookup_ticket", { id: args.id })` for lookup. Validate and
project the required fields from `mcp.result(reply)`. Each operation still needs
a tool definition, schema, skill, tests and the appropriate channel grant.
An unbound read only lists tools. A generic dispatcher requires a write
declaration. See [Rig tool registration](README.md#mcp-tools) and
[trusted MCP reads](#trusted-mcp-reads).

The approval records `auto` in the operation's `mcp` entry along
with the reviewed route, origins and any fixed tool name. Hoot uses the
connection's credential for each request. Plugins never receive tokens or
session IDs. OAuth requires PKCE. Bundled plugins can use their existing
regional read map, App installation exchange for reads, or paired workflow
credentials. Paired workflows declare `steps` as for GraphQL and must pin
write names. Hoot sends the selected workflow credential as a Bearer token.
Scope remote arguments and returned data to the grant before enabling a tool.
A server's list of tools does not grant access to them.

### Protocol negotiation

Hoot uses Rig's `McpConnection` with the official Rust MCP SDK (`rmcp`).
The broker approves each operation and checks the live grant again after
connection setup. Only the approved request goes to the SDK. Server tool
descriptions and instructions cannot change grants or bypass a write preview.

Hoot supports exactly two MCP revisions. The SDK sends a read-only
`server/discover` probe before the first operation and prefers `2026-07-28`
when both revisions are advertised. It uses `result.supportedVersions`
or the supported list in a version error (`-32022`). A server with no
compatible revision cannot run tools.

- **2026-07-28** uses per-request metadata and routing headers.
- **2025-11-25** requires `initialize` and `notifications/initialized`.
  Hoot also tries this handshake when discovery is unavailable on an older
  server. It checks the returned version before sending a tool request.
  Each operation gets an isolated session with best-effort cleanup.

Hoot caches only the revision in memory for up to 15 minutes per plugin,
endpoint and credential headers. The operation's response limit applies to
each JSON body and each SSE event, including during setup. The operation
deadline covers negotiation and dispatch. Session recovery is disabled.
Hoot never replays a write to negotiate a version. Existing approved bundles
pinned to `2026-07-28` continue using that revision without discovery.
Rebuild and review the bundle to opt into negotiation.

Hoot handles URL mode `elicitation/create` requests inside `input_required` and gateway errors with code `-32042` before the plugin receives a reply. Only HTTPS links on the reviewed API origins or OAuth authorization origin are allowed. Hoot shows up to four links privately to the Slack requester or in **Test connection**. Check the destination and remember that the connection is shared. In Slack, use **I’ve signed in** after login or configure [automatic completion checks](../../docs/installation.md#resume-slack-requests-after-mcp-login). The host alone attaches the original opaque `requestState` and keyed `inputResponses` to an unchanged request. Plugins must never supply these fields. Writes require a valid original approval and gateway state. Hoot supports one continuation per request. Legacy errors, writes without state and dashboard tests require a fresh request or retest. Hoot never opens login URLs or collects form data.

### Connect an MCP gateway

These are fictional examples. Use your gateway's published protected resource and OAuth server metadata for the actual origins, scopes, route and registration method.

1. In the generated `access.ts`, set the API origin to `https://api.example.com`. Keep `/mcp/{gateway}` if your service uses gateway slugs. Set the OAuth URLs to `https://auth.example.com/oauth2/authorize` and `https://auth.example.com/oauth2/token`. If supported, keep `mcp` and `offline_access` in the base scopes so reads can refresh.
2. Add `https://auth.example.com` alongside the API origin in `origins`. In the shared `oauth` options use `publicClient: true as const`, `pkce: true as const` and the following reviewed declaration. Pass it to both the access and setup declarations.

```ts
registration: {
  source: "metadata",
  issuer: "https://auth.example.com/oauth2",
  registration_endpoint: "https://auth.example.com/oauth2/register",
  token_endpoint_auth_method: "none",
} as const,
```

3. Build and test the plugin, then upload `plugin.hoot` in Apps. Review the destinations, scopes, protocol and tools. Check that all replicas use the same public Hoot URL. Verify the displayed callback, enter the gateway slug (for example `sample`) and click **Connect**. Hoot keeps an existing client or registers one before opening S256 PKCE consent. Only the public ID goes into OAuth requests.
4. Test the connection and explicitly activate it in each intended Slack channel. Changing the gateway requires renewed consent and channel approval.

**Manual setup and recovery.** If registration is unavailable, check the issuer for an existing public client first. A timeout can mean the issuer created one. Hoot retains an unresolved attempt across restarts and will not silently repeat the request. Reconcile it with the issuer, then choose **Use manual setup** and confirm the verified client ID. If necessary register a public client with authentication method `none`, grants `authorization_code` and `refresh_token`, response type `code` and the exact callback `https://YOUR-HOOT-HOST/auth/plugins/mygateway/callback` (substitute your plugin ID). Never paste a secret or registration token. Replacement clears the previous grant and requires fresh consent and channel approval. Review changed endpoints in a new bundle and use manual setup for a changed client destination or callback.

### Authoring rules

- Use `publicClient: true` in both `auth.oauth2` and `credential.oauth2`. Only the client ID is collected. Confidential clients still use their secret. OAuth over MCP requires PKCE.
- Declare `routeFields: ["gateway"]` in `defineAccess`. Each bound field must be a required, unconditional, single-line, public text setting. The host accepts 1–128 ASCII letters, digits, underscores or hyphens. Every operation must bind exactly those whole path segments. Leave planner `params` empty. For a fixed endpoint remove the setting and `routeFields`, and use a literal HTTPS origin and path.
- The optional OAuth `resource` equals the API origin plus the route template for every operation. The broker expands it from approved settings for authorization, exchange and refresh. Use a separate plugin for a different resource.
- For each additional remote tool, review its behavior and map a fixed remote name to an explicit Hoot operation with a schema, capabilities, a projection, a skill and response fixtures. An unbound read can only send `tools/list`. For a reviewed read, declare `http.mcp("read", api, route, { mcpTool: "lookup_ticket" })`. The broker checks the name before sending. The planner can return `mcp.callTool("lookup_ticket", { id: args.id })`. Validate and project only the fields needed from `mcp.result(reply)`. For a generic dispatcher such as `sample_call_tool`, use `http.mcp("write", api, route)` and a write tool. Dynamic calls require confirmation by default. Operators can enable [trusted MCP reads](#trusted-mcp-reads) and admins can review channel exceptions. Set `mcpTool` on writes to narrow the allowed name.
- If the provider genuinely uses the same scopes for reads and writes, a declaration containing a write can opt in with `allowWriteWithoutScope: true` on `credential.oauth2`. Leave `writeScopes` empty. Explicit write consent, a write grant and confirmation are still required. In Apps, select **Authorize writes with OAuth** for the installed plugin and finish consent. Reauthorizing can change accounts, so you must reapprove this connection in each channel.
- Enter the Slack channel ID and select **Read and write** to allow members to propose actions. Slack asks the requester to confirm each write. **Read only** is the default and removes any existing write grant. **Disabled** revokes both grants for that plugin in the selected channel. Other plugins and channels retain their grants.

### Optional OAuth client registration

For an installed public client, share the same options between
`credential.oauth2` and `auth.oauth2`. Add both the issuer and registration
origins to `defineAccess({ origins })`. For example, extend the MCP template's
`oauth` object with these properties.

```ts
publicClient: true as const,
pkce: true as const,
registration: {
  source: "metadata",
  issuer: "https://auth.sample.example",
  registration_endpoint: "https://auth.sample.example/register",
  token_endpoint_auth_method: "none",
} as const,
```

Use `explicit` for a fixed HTTPS endpoint. With `metadata`, the endpoint is
still pinned for review. Hoot checks the issuer's RFC 8414 document against
both exact strings. A changed path requires a new review even on the same origin.
Hoot owns the callback and S256 challenge. The manual client ID field remains
available. Building, inspecting and installing bundles never register a client.

## Trusted MCP reads

Hoot treats a generic MCP call as a read only when someone reviewed that remote tool as a read and the gateway lists it during the current run. A reviewed read counts against the read budget, uses read retries and includes its result as evidence. No approval or write receipt is required. The dispatcher still needs a channel write grant.

A server annotation is advice. `annotations.readOnlyHint: true` alone never makes a call a read. A tool that reports `readOnlyHint: false` or `destructiveHint: true` asks for confirmation even when it was reviewed. There are two reviewed lists:

- An administrator marks tools read-only in **Apps** when approving the connection's tool catalog (see [Reviewed reads](#reviewed-reads)). This covers shared API-key connections. The tool's description, schemas and hints must still match what was reviewed.
- The operator lists remote tool names under `reads` in `HOOT_MCP_READS`. Use this for connections the dashboard review cannot reach and for tools a selector recommends.

To list reviewed reads, pin a plugin to a specific endpoint or explicitly pair a dispatcher with a selector, set this variable on each worker and restart Hoot.

```sh
HOOT_MCP_READS='{"sample":{"endpoint":"https://api.example.com/mcp/sample","reads":["Example_SelectTools","Example_ListItems"],"selectors":{"Example_UseTool":"Example_SelectTools"}}}'
```

Hoot checks the exact plugin, endpoint and connection against the broker’s own observation of `tools/list`. Use the remote name in `args.name`. Hoot checks the outgoing request again. Text in a prompt or tool description cannot authorize a read.

For nested calls, automatic discovery pairs one selector whose output schema declares a string `query_id` and a `tools` array with one dispatcher whose input schema declares string `tool_name` and `query_id` fields. For a pinned gateway, the `selectors` map replaces automatic pairing and binds a nested dispatcher to its recommendation tool. The selector must be a reviewed read and return `result.structuredContent` with a string `query_id` and a `tools` array. An item needs `name` or `tool_name`. A nested call is a read only when `reads` lists the inner tool, the item does not report `read_only: false`, `readOnlyHint: false` or `destructiveHint: true`, and the call matches both the inner tool and query ID in `arguments`. Otherwise normal approval rules apply, even to a name like `Gmail.ListEmails`.

Upgrading: earlier versions trusted `readOnlyHint: true` without a review. After upgrading, such tools ask for confirmation until an administrator marks them read-only or the operator adds them to `reads`.

### Reviewed reads

An administrator's approval of a tool catalog is the read list for that connection's generic MCP dispatcher. A call through it skips the write confirmation only when all of these hold:

- the tool is marked read-only in the current approval, or the operator listed it under `reads` in `HOOT_MCP_READS`;
- the broker listed the tool in this run from the same endpoint and shared connection, and its description, schemas and hints still match what was reviewed;
- the server does not report the tool as not read-only or destructive.

A server hint can only withdraw a reviewed read. It never makes one. Every other call follows the channel's normal approval rules. Hoot loads the approval when a run starts and checks that it is still current before each such read, so revoking it takes effect on the next call.

Upgrade note: earlier versions treated a tool as a read when the server set `readOnlyHint: true`. After upgrading, those tools ask for confirmation until an administrator marks them read-only or the operator lists them.

### Result length and discovery

When a variable-length output string reaches its declared `maxLength`, Hoot conservatively flags the validated result with `truncated: true`. A string exactly at its limit can be complete. The warning `plugin.output` includes the tool and limit, never its output. If this happens frequently, paginate or project smaller, complete objects. Explicitly report clipping before serializing results. A plugin that clips below the declared limit without a flag cannot be detected reliably.

Hoot caches a bounded summary of MCP listings and recognized structured recommendations for 45 minutes. Put descriptions and parameter names in the standard metadata fields. Never put user data into a schema or description. The cache conveys no authorization.

### Administrator-configured destinations

A portable API-key HTTP plugin can declare one destination at install time by using
`destination: { label: "Service server URL" }` in `defineAccess`. Use the exported
`DESTINATION_ORIGIN` as the only entry in `origins` and as the origin of each HTTP
operation. Routes and credential placement are still fixed when you build.
The dashboard asks for one HTTPS origin while reviewing a local archive, then
shows the concrete permissions and fingerprints before the administrator approves.
The runtime and planner cannot supply or replace the server URL. This version
does not support mixed fixed destinations, OAuth, GraphQL, or MCP in the same
declaration. Disconnect a configured instance before reviewing a different origin.

### Request a human selection

A read operation or a host-enforced read-only workflow preview may return `{ clarification: string, choices: [{ label, value }] }` when it
cannot choose a target from the current request. Use a human-readable label and a stable
opaque value, not a raw ID as both. The host shows up to 25 options privately to the
requester. Values must be unique, 1–128 ASCII characters, start with a letter or digit,
and contain only letters, digits, `.`, `_`, `:`, or `-`. Interactive labels are limited
to 75 characters and the question to 512 UTF-8 bytes. For a larger or incomplete list,
return a plain `clarification` with readable names and ask the requester to narrow it.

A selection supplies the exact stored value to the resumed run. It does not grant access,
confirm any write, or retry an earlier mutation. Normal connection and write policy still
apply. An original request can collect three choices, keeping earlier selected values for the resumed model; beyond that, Hoot falls back to a private text clarification. The Slack message may disappear between sessions; its encrypted request expires
within 15 minutes. If buttons cannot be delivered, Hoot can privately show the option names
so the requester can reply with one.
