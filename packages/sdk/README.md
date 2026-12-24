# Hoot plugin SDK

See [Author a portable HTTP plugin](BUNDLES.md) for the Bun CLI, offline fixtures, archive format and release process.
For MCP servers, use the [MCP starter](BUNDLES.md#hosted-mcp-servers). Hoot negotiates the protocol revision automatically.

Install with `npm install @pmdroid/hoot` or `bun add @pmdroid/hoot`. The package ships ESM JavaScript and TypeScript declarations.

```ts
import { definePlugin } from "@pmdroid/hoot";

export default definePlugin({
  id: "sample",
  run: ({ args }) => ({ done: { data: args, link: "" } }),
});
```

The SDK supports trusted, bundled GraphQL integrations and single-read REST integrations. A service exports a default `definePlugin({ id, run })` from `plugins/<id>/index.ts`. See the [fixture](https://github.com/pmdroid/hoot/blob/main/packages/sdk/index.test.ts) for a complete operation.

A synchronous run receives the operation, JSON arguments and previously fetched results. Return one request or a final summary. The host validates each request, adds credentials and performs network I/O outside QuickJS. It reruns the planner with the result appended. Derive every step from input. Avoid clocks, random values, mutable state, promises and browser or Node APIs.

From the Hoot repository root, use Bun 1.3.14 to run `bun test packages/sdk` and build with `bun packages/sdk/build.ts <id> <output.js> [entry.ts]`. The entry defaults to `plugins/<id>/index.ts` and must be inside the repository. The output is a single script defining `globalThis.hootRun`. Only build reviewed source. Bundling does not type-check TypeScript or guarantee QuickJS compatibility. Exercise the final bundle in the Rust tests.

A new service needs an explicit host operation policy. Hoot registers manifest tools with Rig for each run. Each tool must bind to an operation the host already approves, so a new tool for an approved operation needs no Rust tool code. A provider without a `tools.ts` keeps its built-in tool list until it migrates. This contract does not allow arbitrary uploads, network destinations, self-declared write approval or access to OAuth tokens.

## REST reads

A REST service can use `defineRestPlugin` instead of writing `run` by hand. Every operation is exactly one read followed by a summary.

```ts
import { defineRestPlugin } from "@pmdroid/hoot";

export default defineRestPlugin("sample", {
  items: {
    plan: (args) => ({ limit: args.limit ?? 5, state: "open" }),
    project: (data) => ({ items: data.items.map((i: any) => ({ id: i.id, title: i.title })) }),
  },
  account: { project: (data) => ({ name: data.name }) },
});
```

With no results, the plugin returns `{ read: { operation, options } }`. `plan` is optional and may return only named strings (up to 256 characters), booleans and safe integers. After the host performs the read, it reruns the plugin with one result. `project` must return a plain object with only the fields that may be shared. The plugin returns `{ done: { data, link: "" } }`. Unknown operations, a second result and non-object summaries throw. See the [fixture](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/rest/index.ts) and its [tests](https://github.com/pmdroid/hoot/blob/main/packages/sdk/rest.test.ts).

The Rust host in [rest.rs](https://github.com/pmdroid/hoot/blob/main/src/providers/rest.rs) enforces the same contract. Each provider lists its approved operations, option names and largest `limit`. The host rejects other operations before running the plugin. It also rejects mismatched or extra steps, unapproved options, nested values, out-of-range limits and malformed summaries. The provider module chooses the endpoint from the validated options and adds credentials. It sends a GET with the shared retry policy and a response ceiling of at most 1 MiB. The host builds the evidence link. [GitHub](https://github.com/pmdroid/hoot/blob/main/plugins/github/index.ts) keeps its own 2 MiB fetch ceiling. Its host removes patches and API links, then refuses anything still above 1 MiB before running the plugin. GraphQL plugins keep using `request` steps.

## Adding a bundled plugin

`build.rs` bundles every directory with a `plugins/<id>/index.ts` as `$OUT_DIR/<id>.js` and registers it in the generated `$OUT_DIR/bundles.rs`. The directory name is the plugin id. No list in Rust needs editing. Test-only bundles are discovered the same way from `packages/sdk/fixtures/<dir>/index.ts`, registered as `<dir>_fixture` in test builds only.

A plugin whose tools use `defineToolPlugin` (see [Tools without provider Rust](#tools-without-provider-rust)) needs nothing else. The [broker](https://github.com/pmdroid/hoot/blob/main/src/broker.rs) loads each bundled plugin and performs the calls its [access manifest](#declaring-network-access-and-credentials-access-manifest-v1) declares. The [Sentry plugin](https://github.com/pmdroid/hoot/blob/main/plugins/sentry/index.ts) is the reference for REST reads. Add Bun tests beside the plugin and Rust tests that run the built bundle.

## Declaring tools and skills

The model-facing metadata for a provider lives in `plugins/<id>/tools.ts`, next to the planner. Import it from `@pmdroid/hoot/tools`. This module uses Zod and runs only in Bun at build time. Never import it from `index.ts`, so neither Zod nor schema generation enters a QuickJS bundle.

```ts
import { definePlugin, defineSkill } from "@pmdroid/hoot";
import { defineTools, tool, z } from "@pmdroid/hoot/tools";
import plugin from "./index";

const tools = defineTools({
  plugin,
  displayName: "Sample",
  icon: { path: "M12 1L23 12L12 23L1 12Z", color: "#8056E5" },
  description: "Open items from the sample service.",
  tools: [
    tool({
      name: "list_items",
      operation: "items",
      access: "read",
      capabilities: ["sample"],
      description: "List open items. Use sample_account for the connected account instead.",
      input: z.strictObject({
        limit: z.number().int().min(1).max(10).optional().describe("Items to return, 1 to 10."),
      }),
      example: { limit: 3 },
    }),
  ],
  legacy: { sample_items: "list_items" },
});

export default definePlugin({
  id: "sample",
  name: "Sample",
  tools,
  skills: [
    defineSkill({
      name: "overview",
      description: "Browse the open items in this account.",
      instructions: "./SKILL.md",
      tools: ["sample_list_items"],
    }),
    defineSkill({
      name: "triage",
      description: "Identify the next open item to handle.",
      instructions: "./skills/triage.md",
      tools: ["sample_list_items"],
    }),
  ],
});
```

The packaged `templates/sample` directory is a complete root-only starter for the authoring CLI. Copy the directory, rename its plugin ID and tool prefix together, and keep the planner in `index.ts`. The build-time overload of `definePlugin` takes the result of `defineTools`. It also accepts `auth` and `config` declarations. Those stay out of skill metadata. Leave tool names inferred so TypeScript checks the exact public names. Replay aliases and tools from other plugins are invalid.

Write plain UTF-8 Markdown beside `tools.ts`. Only the declared files are read, as data. The path `./SKILL.md` marks the one default regardless of name or order. Each optional file is directly under `./skills/` with a lowercase slug ending in `.md`. Use a unique skill name starting with a lowercase letter followed by lowercase letters, digits or underscores (48 characters total). Give each skill a one-line description up to 256 characters and at least one public tool. No frontmatter is needed. The build rejects links, duplicate files, blank bodies, more than 16 skills, over 32 KiB per body or over 128 KiB per plugin. The combined skill manifest is limited to 2 MiB.

### Migration and revision handling

Keep short `instructions` and `writeInstructions` while supporting older hosts. Move general procedures to the default guide and separate write procedures into a specialist referencing the relevant write tool. Remove inline guidance when all hosts support on-demand loading. Every bundled tool provider now needs a default. Eligibility requires authorization for **every** tool declared by the skill. Keep mutually exclusive reads in separate skills (Sentry fixed and all-project lists) and isolate writes from common reads. Each Datadog specialist can load directly by ID without fetching the default. Recheck the offer on each selection.

Cargo watches the plugin and SDK directories and generates `skills.json` alongside `tools.json`. For standalone builds call `buildSkills(provider, pluginDirectory)` from `@pmdroid/hoot/skill-build`. Keep that Node/Bun module out of QuickJS. Version 1 separates metadata from bodies keyed by `plugin/name`. The outer `tools_sha256` matches the host catalog. Each plugin revision hashes the version, plugin ID, single-provider tool manifest digest and sorted skill metadata including SHA-256 body digests. Pin this revision in the reviewed bundle and install, replace or roll back both manifests and the planner together. Never take the expected revision from an unverified download.

Use `eligibleSkills(bundle, offered)` for descriptions and `loadSkill(bundle, pinnedRevision, id, offered)` for each selected body. Pass a fresh set of authorized public tool names each time. All referenced tools must be available. The host still checks live grants and requester confirmation on execution. Rig lists only eligible IDs and descriptions. For a migrated plugin this replaces both inline instruction fields. Put write details only in a guide that declares its write tool. Keep descriptions safe to show before selection. A guide cannot change the approved connection, grant access, or bypass confirmation.

### How Rig receives tools

Hoot registers each authorized plugin operation as a Rig `DynamicTool` before the first model request. The model can call it immediately and on later turns. A fresh Slack message rebuilds the registry from current grants. Text-only requests have no tools.

`load_skill` supplies optional Markdown guidance, for example `{"id":"acme/investigate_alert"}`. It never changes tool availability. Each load counts against local and total call limits. The 4 KiB guide index counts toward the combined 32 KiB guide budget. Each body is delivered once per run.

### MCP tools

For a gateway that lists remote tools, declare one dynamic MCP call operation with a string `name` field. To support inputs, accept a JSON string in `arguments` or `arguments_json`. Hoot registers up to 32 remote tools per run under names prefixed with `mcp_`. Each call goes through the original plugin planner, live grant checks, broker and approval policy.

- A successful list response can supply tools for the next Rig turn. A cold cache can require a plugin list call. Hoot reuses compatible direct tool schemas from the encrypted discovery cache for up to 45 minutes, subject to the original scope and revision checks.
- Include an explicit object `inputSchema` even for a zero-argument operation. Hoot supports bounded nested objects, arrays and scalar fields. It excludes defaults and examples. Incomplete or unsupported schemas, ambiguous dispatchers and operations outside the registration limits remain accessible through the authorized plugin tools.
- A recommendation requiring a selection ID can expose a tool during the current run. The selection ID stays out of the reusable cache. A new run must obtain a fresh selection. Cached metadata never grants read permission or waives confirmation.

### Tool fields

- `name` is local. The advertised name is `<provider>_<name>`, at most 64 characters.
- `description` says when to use the tool and which tool to use instead, in up to 600 characters. Do not add an example yourself.
- `input` must be a `z.strictObject`. Every field needs `.describe()` and the constraints the host enforces: ranges, patterns, choices and which fields are optional. Transforms, defaults, dates and other values JSON Schema cannot express are rejected.
- `example` is checked against the schema. The manifest appends `Example arguments: {...}` to the description Rig sends, because models often ignore JSON Schema `examples`.
- `access` is `read` or `write`. A write still needs the host's confirmation and receipt. Declaring it does not grant it.
- `capabilities` names the host connections or permissions that enable the tool, such as `datadog` or `writer`. Declare `delegate` on every write that starts work in another agent or spends money. Hoot then asks the requester every time, and no channel setting can skip that preview.
- `operation` binds the tool to a planner operation. It stays stable when the advertised name changes. `defineRestPlugin` lists its operations automatically. A GraphQL plugin passes `operations` to `definePlugin`.
- `legacy` maps former advertised names to a current local name. The host accepts them from stored proposals and replays but never advertises them.
- `instructions` are optional, at most 1,500 characters. Older hosts append them when a provider tool is available.
- `writeInstructions` are optional guidance for older hosts that offer a write tool. Rig ignores both inline fields for plugins with skills.
- A standalone lookup name belongs to its host lookup. A provider may declare it only bound to that lookup (`<provider>/<operation>`), so the name never changes meaning.

Hoot checks each declaration when it loads the manifest and refuses to start if any check fails: each tool's operation must be listed by its planner and either have a reviewed `<provider>/<operation>` host binding or run generically from the plugin's bundle with an `output` schema, names must be unique and not host-owned, capabilities must be well-formed names other than `always`, `access` must match whether a bound operation needs confirmation, the example must pass both the schema and the host's own validation, and schemas may use only `type`, `description`, `properties`, `required`, `additionalProperties: false`, string `minLength`, `maxLength`, `x-maxUtf8Bytes`, `pattern` and `enum`, and numeric `minimum` and `maximum`. At each call the host checks the arguments against the schema and its own rules, then checks the channel's current connections and policy.

`defineTools` throws on duplicate or reserved names, host-owned provider ids such as `slack`, unknown operations, invalid schemas, unsupported access modes, missing descriptions, mismatched examples and oversized text. A plugin without `tools.ts` keeps building unchanged.

`build.rs` runs [tools-build.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/tools-build.ts), which loads every `plugins/<id>/tools.ts` and writes `$OUT_DIR/tools.json`. Adding or changing a tool does not require editing a list in Rust. The provider id must match the directory. The manifest is versioned and deterministic. It contains ids, prose, planner operations, JSON Schemas for inputs and outputs, examples, bindings and legacy names. It never contains credentials, runtime data or code. Inspect it with `bun packages/sdk/tools-build.ts /tmp/hoot-tools.json`.

For byte-limited text, wrap the string schema with `utf8(z.string().min(1), 100)` before adding the description. Hoot checks `x-maxUtf8Bytes` on the decoded string. Standard JSON Schema readers count code points for `maxLength` and may ignore the byte extension. State the byte limit in the field description too. Use `decimalPattern(max)` inside an anchored pattern for positive decimal IDs that must fit an integer type.

When adding or renaming a tool, update the [parity matrix and regression fixtures](TOOL_PARITY.md). The GitHub [argument cases](https://github.com/pmdroid/hoot/blob/main/plugins/github/tool-cases.json) exercise the SDK schema and host validation. The Rig tests compare the generated declarations with the actual OpenRouter request.

For regional reads, declare a `regions` map in the operation options. Each site maps to a listed HTTPS `origin` and an approved evidence `link` (empty for no link). Hoot requires a grant containing exactly that site. Use `clock: true` to receive the same host timestamp in `args.now` during planning and projection. One no-argument read can set `defaultRead: true` for text-only conversations. The [HTTP fixture operations](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/http/access.ts) show how to declare read-only POST searches and two API key headers.

The [HTTP](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/http/tools.ts) and [GraphQL](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/graphql/tools.ts) fixture show complete declarations. [tool-cases.json](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/tool-cases.json) lists arguments that the Bun tests check against the generated schemas and the Rust tests check against host validation. Add cases there when you change a constraint.

## Tools without provider Rust

A plugin can run its tools with no provider-specific Rust at all. Write the planner with `defineToolPlugin` and give every tool an `output` schema:

```ts
// plugins/sample/index.ts
import { defineToolPlugin } from "@pmdroid/hoot";

export default defineToolPlugin("sample", {
  count: { read: (args) => ({ words: args.text.split(/\s+/).length }) },
  save: {
    preview: (args) => ({ summary: `Save “${args.title}”`, data: { title: args.title } }),
    commit: (_args, target) => ({ saved: true, title: target.title }),
  },
});

// plugins/sample/tools.ts, in the tool() options
output: z.strictObject({ words: z.number().int().min(0) }),
```

The host dispatches these tools through one path:

1. It validates the arguments against the input schema and records a versioned `HostInvocation`: plugin, manifest revision, tool, operation, the grant's connection, validated arguments, sorted capability references and the declared access.
2. It checks the channel's live policy. A generic tool runs only through an approved grant of its own plugin: the read grant for a `read` tool and the write grant for a `write` tool. That grant's connection is recorded in the invocation, and every declared capability must be named by an approved grant of the same plugin. Capabilities can only narrow access.
3. A `read` tool runs `read`. The host accepts only `{done: {data, link: ""}}` and refuses data that does not match `output`.
4. A `write` tool runs `preview` and stages `{summary, data}` as a proposal. The requester sees `summary` and is the only person who can confirm it. On confirmation the host checks the stored invocation again against the current manifest revision, live grant connection, capabilities and arguments, runs `preview` again and refuses if the result changed, then runs `commit` once with the confirmed `data`. A plugin cannot finish a write without confirmation, and a read cannot draft one.

Output schemas use strict objects, arrays with `maxItems`, strings, integers, numbers, booleans and nullable values. Legacy names keep working for stored proposals. A proposal made under another manifest revision is refused.

Use [local handlers](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/memo/tools.ts) for computation or [HTTP handlers](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/http/tools.ts) for brokered calls. An HTTP tool must match its approved operation and access class. The channel grant must supply every required capability and its resource object must equal the planned route parameters exactly. Use an empty object only for routes with no placeholders. Other scope formats and ambiguous connections are unsupported.

For paginated reads, an optional `next(pages, args)` returns another plan for the same operation and route parameters, or `null` to finish. The host accepts up to five pages within the QuickJS input limit. The third argument to `project` contains all pages. Each page and retry requires live access. Successful GET tools can cite the approved URL without query parameters. For writes the host displays the method, URL and body and binds the request digest and grant to the requester’s proposal.

## Declaring app authentication

Place authentication declarations in a separate `plugins/<provider>/auth.ts` module that default-exports one form, or an array of forms in display order. [auth-build.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/auth-build.ts) discovers every reviewed `plugins/<id>/auth.ts` in the repository and emits JSON for the Rust host, so adding a plugin needs no registration edit. Discovery refuses a form for another provider and a named form export that the default export leaves out. Keep declarations separate from the QuickJS planner so the planner never handles authentication material.

```ts
import { auth } from "@pmdroid/hoot/auth";

export default auth.oauth2({
  id: "sample",
  provider: "sample",
  label: "Sample OAuth",
  authorizationUrl: "https://example.org/oauth/authorize",
  tokenUrl: "https://api.example.org/oauth/token",
  scopes: ["issues:read"],
  writeScopes: ["issues:write"],
});
```

Each form ID must be unique and stable across upgrades. A provider can offer multiple forms, as [GitHub](https://github.com/pmdroid/hoot/blob/main/plugins/github/auth.ts) does for installation authentication and user OAuth. The OAuth strategy defines client ID and client secret fields. The GitHub App strategy defines app ID, slug, account owner and a private key file with an 8 KiB limit on decoded PEM bytes.

New OAuth registrations default to PKCE and space-separated scopes. The host adds `writeScopes` to the base scopes only when writes are enabled. Leave client values, callback URLs, state and PKCE challenges to the host.

Review the provider endpoints and permissions in the Rust host before enabling a service. A declaration alone cannot authorize network requests. Inspect the resulting public metadata with `bun packages/sdk/auth-build.ts /tmp/hoot-auth.json`.

## Declaring Apps setup

A plugin describes its whole Apps entry in `plugins/<id>/setup.ts`: card text, setup guide, auth methods, settings, dropdown sources and actions. Import it from `@pmdroid/hoot/setup`.

Optionally pass `icon: { path, color }` to `defineSetup`. Use one filled SVG path on a 24 × 24 canvas (up to 4096 ASCII characters) and a six-digit hex color such as `#8056E5`. Supply the path data alone. URLs, markup and CSS are rejected. For multicolor artwork, place a 64 × 64 raw RGBA8 file named `icon.rgba` beside `setup.ts` before building the bundle. The inline path takes precedence if both are present. Omit both for the default monogram. Upgrade the host before installing an entry with the new optional field.
Hoot renders every entry with one generic dashboard renderer, so a plugin that uses the supported fields needs no React, routes or frontend registration.

```ts
import { auth } from "@pmdroid/hoot/auth";
import { defineSetup, field, section, source } from "@pmdroid/hoot/setup";
import plugin from "./index";

const key = auth.apiKey({ id: "sample_key", provider: "sample", label: "Sample API key" });

export default defineSetup({
  plugin,
  displayName: "Sample",
  summary: "Start cloud tasks in a chosen repository.",
  category: "agents",
  guide: ["In Sample, open Settings, then API keys, and create a scoped key.", "Paste it below."],
  auth: [{ form: key, description: "Stored encrypted and never shown again." }],
  sources: {
    organizations: source({ operation: "organizations", item: { value: "id", label: "name" } }),
    repositories: source({
      operation: "repositories",
      inputs: ["organization"],
      search: true,
      item: { value: "full_name", label: "full_name", detail: "description" },
    }),
  },
  sections: [
    section({
      id: "target",
      title: "Target",
      fields: [
        field.dynamicSelect({
          id: "organization",
          label: "Organization",
          source: "organizations",
          required: true,
        }),
        field.dynamicSelect({
          id: "repository",
          label: "Repository",
          source: "repositories",
          inputs: { organization: "organization" },
          required: true,
        }),
        field.boolean({ id: "autoCreatePR", label: "Open a pull request when done" }),
        field.text({
          id: "prTitlePrefix",
          label: "Title prefix",
          visibleWhen: { field: "autoCreatePR", equals: true },
        }),
        field.slackChannel({ id: "channel", label: "Channel", required: true }),
      ],
    }),
  ],
  actions: { test: { operation: "account" }, rotate: {} },
});
```

- **Ids are stable.** The plugin id comes from the planner. Field ids are settings keys in `lowerCamel` or `snake_case`. Section, source and auth choice ids are `snake_case`. Renaming any of them orphans saved values.
- **Auth choices** are `auth.oauth2`, `auth.githubApp` or `auth.apiKey` forms for the same provider, in display order. Only their ids, labels, kinds and input fields enter the manifest. OAuth endpoints, scopes and parameters stay in `auth.json` for the host. `auth.apiKey` declares one write-only `api_key` secret (`maxBytes` 16 to 8192, default 4096). The host decides how the key is sent to the provider's approved endpoints.
- **Fields** are `text` (length, pattern, multiline, placeholder), `number` (required `min`/`max`, `integer`), `secret`, `file` (`accept` extensions, `maxBytes`), `boolean`, `select` (static `choices`, `multiple`), `dynamicSelect` (a plugin `source`) and `slackChannel` (the host's picker of approved channels). `required` applies only while a field is visible.
- **Conditions.** `visibleWhen` is `{ field, equals }`, `{ field, oneOf }` or `{ auth: [choiceIds] }`. A condition can target only text, number, boolean and single-value select or dynamic select fields.
- **Defaults** must satisfy the field's constraints. Secrets, files, dynamic selects, Slack channels and multiple selects cannot have defaults. Booleans default to `false`.
- **Option sources** name a planner operation the host has approved as a read. A source lists its required `inputs`. Each dynamic select binds every input to another field, which gives dependencies such as organization → repository. The host calls the operation with the inputs, `limit` (`pageSize`, default 50), `query` when `search` is true and an opaque `cursor` from the previous page. The operation returns `{ items: [...], cursor?: string }`. `item` names the keys holding each option's stored value, label and optional detail. The host drops items whose value fails `valuePattern` and checks selected values again on save.
- **Actions.** `connect` is present when there is an auth choice and `disconnect` is always present. `test` runs a read operation against the saved credentials. `rotate` replaces stored secrets and files. Labels and confirmation text are optional. How each action works (an OAuth redirect, a GitHub App installation or a saved key) follows from the auth kind, not from plugin code.
- **Text** is plain text. Labels, help, guide steps and confirmations reject control characters, HTML-like markup and URLs. Unknown properties, functions and unsupported kinds throw instead of being dropped.

`defineSetup` also rejects duplicate ids, references to unknown fields, sources, operations or auth choices, inputs bound to secrets or files, and dependency cycles across conditions and inputs. [types.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/setup/types.ts) shows the compile-time checks, and [setup.test.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/setup.test.ts) shows each runtime rejection.

`build.rs` runs [setup-build.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/setup-build.ts), which loads every `plugins/<id>/setup.ts` and writes `$OUT_DIR/setup.json`. An invalid declaration fails the build. Inspect the output with `bun packages/sdk/setup-build.ts /tmp/hoot-setup.json`. [SETUP_MANIFEST.md](https://github.com/pmdroid/hoot/blob/main/packages/sdk/SETUP_MANIFEST.md) describes the JSON for host and dashboard work.

The [sample agent](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/setup/setup.ts) fixture has an API key, an organization → repository dropdown, an `autoCreatePR` toggle and a Slack channel picker. A [GitHub fixture](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/setup/github.ts) offers the existing GitHub App and OAuth forms as auth choices. Regenerate the checked-in [manifest](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/setup/manifest.json) with `bun packages/sdk/setup-build.ts packages/sdk/fixtures/setup/manifest.json --fixtures`. The tests fail when it is stale.

## Declaring network access and credentials (access manifest v1)

New providers do not need Rust code for HTTP, authentication or signing. Declare the service in `plugins/<id>/access.ts`, plan calls with `defineHttpPlugin` in `plugins/<id>/index.ts` and ask a host reviewer to approve the declaration. [access-build.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/access-build.ts) finds every `plugins/<id>/access.ts` and writes `access.json` for the Rust broker in [broker.rs](https://github.com/pmdroid/hoot/blob/main/src/broker.rs).

```ts
import { credential, defineAccess, http } from "@pmdroid/hoot/access";

const API = "https://api.sample.example";

export default defineAccess({
  plugin: "sample",
  origins: [API],
  credential: credential.apiKey({
    fields: [
      { name: "api_key", label: "API key", kind: "secret", max_bytes: 128 },
      { name: "app_key", label: "Application key", kind: "secret", max_bytes: 128 },
    ],
    headers: [
      { name: "X-Api-Key", field: "api_key" },
      { name: "X-Application-Key", field: "app_key" },
    ],
  }),
  operations: {
    items: http.get(API, "/v1/projects/{project}/items", { query: ["limit"] }),
    search: http.post("read", API, "/v1/search", { maxBytes: 65536 }),
    graph: http.graphql(
      API,
      "/graphql",
      "query Items($first: Int!) { items(first: $first) { id } }",
    ),
    create: http.post("write", API, "/v1/projects/{project}/items", { timeoutMs: 5000 }),
  },
});
```

- **Origins and routes.** Origins are bare `https://host[:port]` values. Routes are fixed paths whose `{name}` placeholders each fill one whole segment. The host percent-encodes parameters, so `/` and `?` cannot escape a segment, and it refuses `.` and `..` values.
- **Operations.** `get` reads. `put`, `patch` and `del` write. `post` must state `"read"` or `"write"`, which covers read-only search APIs that only accept POST. `graphql` operations carry a fixed document with exactly one `query` (read) or `mutation` (write). Plans only supply variables.
- **Limits.** `maxBytes` defaults to 256 KiB and is at most 1 MiB. `timeoutMs` defaults to 12 seconds and is at most 30 seconds. Request bodies are limited to 64 KiB.
- **Credentials.** `apiKey` places up to four text fields into named headers with an optional `Bearer `, `Token ` or `Basic ` prefix. It cannot use reserved headers such as `Host`, `Cookie` or `Content-Type`. `oauth2` uses host-managed client ID and secret fields, single-use state, PKCE by default, the redirect URI `<public URL>/auth/plugins/<id>/callback` and refresh. `privateKey` keeps an RS256 PEM in the host, which signs a short-lived JWT with `iss` set to the `issuer` field. If `exchange` is set, the host trades the JWT for a token at a declared route, filling placeholders such as `{installation}` from text fields. That is how GitHub App installation tokens work.

The planner names one declared operation per step:

```ts
import { defineHttpPlugin } from "@pmdroid/hoot";

export default defineHttpPlugin("sample", {
  items: {
    plan: (args) => ({ params: { project: args.project }, query: { limit: 5 } }),
    project: (data) => ({ items: data.items.map((i: any) => ({ id: i.id })) }),
  },
});
```

It returns `{ call: { operation, params, query, body } }`, then `{ done: { data, link: "" } }` after the host replays the response. Plans cannot name URLs, headers, credentials or confirmation flags. The host rejects undeclared query names, missing or extra route parameters, nested values and bodies on GET or DELETE.

### What the host enforces

The broker admits a declaration only if [approved.json](https://github.com/pmdroid/hoot/blob/main/src/broker/approved.json) covers it. That file is host code, kept outside `plugins/` and reviewed separately. Every origin, every operation with its read or write class, the credential kind, approved header names, OAuth endpoints and the token exchange URL must be listed. If any part is not covered, the plugin gets no network access, so editing `access.ts` cannot widen it. Bundled declarations are checked in `cargo test`. Installed plugins will store the same approval shape per version (PAS-3898).

`bun test plugins/host-boundary.test.ts` counts mentions of bundled plugin IDs per file in production Rust and UI TypeScript, including comments. Each directory with `plugins/<id>/index.ts` supplies an ID. Matches ignore case and count unless an ASCII letter or digit immediately precedes the ID. Counts must match `plugins/host-boundary.json` exactly. A PR that removes mentions must lower the affected counts in the same change and delete entries that reach zero.

An access declaration requires `plugin`, `origins`, `credential` and `operations`. Only the optional `connection` field may extend it. Tools, setup and plugin skills are separate declarations, so selecting or loading a skill cannot add endpoints, credential access or write authority. A skill's tool list can only narrow what the approved declaration already allows.

On every request the host rebuilds the URL from the declaration and checks the final origin. It adds the credential itself, enforces the deadline and response ceiling, and refuses 3xx responses instead of following them. Reads are retried with the shared backoff. A write runs only with a host-issued confirmation bound to the request digest (plugin, operation, method, URL and body). That confirmation creates a durable single-use receipt in `plugin_write_receipts` before sending. A timeout, interrupted response or 5xx is recorded as `uncertain` and is never retried automatically. An OAuth grant without write consent cannot write.

Every request runs as a host-resolved principal. The host builds it from the verified Slack channel and that channel's approved grant for the plugin and access class, then loads the credential of the grant's connection. Tool arguments, plugin plans and `access.ts` cannot name a connection, user or token, so neither the model nor the plugin can switch to another principal. A principal for another plugin or the other access class covers no request. Only channel connections exist today. Personal connections (PAS-3960) will use a separate namespace, and until then the host refuses them.

OAuth state is stored only as a SHA-256 digest in `plugin_oauth_state`. It is bound to the plugin and dashboard session and consumed by `DELETE … RETURNING`, so consent can start on one replica and finish on another. Grants in `plugin_grants` are encrypted with the workspace key and bound to the plugin and connection. Refresh locks the grant row and rereads it, so replicas racing near expiry rotate the refresh token once. See the [fixture declarations](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/http/access.ts) and the [host acceptance tests](https://github.com/pmdroid/hoot/blob/main/src/broker/tests.rs).

### Existing shared connections

For an existing encrypted connection that supports OAuth or a signed exchange, see [GitHub access](https://github.com/pmdroid/hoot/blob/main/plugins/github/access.ts) and its [read sequence](https://github.com/pmdroid/hoot/blob/main/plugins/github/reads.ts). The reviewed `connection` declaration pins the resource field, OAuth form, signed discovery operation, prerequisite reads, headers, exchange body, path parameters and citation templates. The broker supplies the authorized resource and mode separately from tool arguments. The planner receives neither keys nor tokens.

A sequence can request up to twelve GETs, including its prerequisites. Each request rechecks the channel and credential revision. Only declared path fields may expand into multiple segments. The wire ceiling is twice the projected input limit to allow removal of declared fields before replay. QuickJS still enforces a 2 MiB limit on the combined input. Unsigned integers above the safe JavaScript range cross this boundary as decimal strings.

### Migration notes

- Migration `0021_plugin_broker.sql` only adds tables. Existing `connection_credentials`, `plugin_credentials` and the GitHub OAuth state columns are unchanged, and existing grants, the GitHub OAuth callback (`/auth/github/callback`), GitHub App installations, channel grants and environment fallbacks keep working without reconnecting.
- The GitHub OAuth destinations used to be hardcoded in `settings/credentials.rs`. They now come from the `oauth` entries in `approved.json`. The values are the same. The Linear entries were removed with the Linear bundle.
- GitHub uses the existing nine tool names, skill and shared read grant. OAuth discovery selects the active installation for the approved account. App credentials keep the saved installation ID. Each repository lookup checks membership again, including public repositories. Unknown scopes fail closed.
- The migration leaves the Apps forms, environment variables, callback routes, encrypted credential formats and rotation checks in place. No database changes or reconnection are required. The setup test uses the operation declared in `plugins/github/setup.ts`.

## Cloud agent plugins

The [offline fixture](https://github.com/pmdroid/hoot/tree/main/packages/sdk/fixtures/agent) demonstrates the SDK contract. It plans requests and maps supplied responses without credentials, network calls or billable tasks. Host execution and approval handling are separate work.

- In `index.ts`, use `defineAgentPlugin` from `@pmdroid/hoot/agents`. The start plan must preserve the exact prompt and target in a JSON body of up to 16 KiB. Use the approval UUID (`request_id`) as a client task ID when supported.
- Project the start response into a status and remote IDs matching the status path placeholders. The status handler receives responses in path order. Return a state from `STATUSES` and optionally a summary and HTTPS link. Use only visible assistant output for the summary.
- In `setup.ts`, use `defineSetup` with one `auth.apiKey` form, a required Slack channel picker, a required single target and optional expiry text.
- In `agent.ts`, use `defineAgent` to bind those fields, choose `repository` (owner/name) or `slug`, and declare the API origin, launch path, up to three status paths, fixed headers, web prefix and side effects.
- In `tools.ts`, declare `start_task` as a write and `task_status` as a read with the `agents` capability.

Run `bun packages/sdk/agent-build.ts agents.json --fixtures` to generate the fixture contract and setup together. Omit `--fixtures` to discover declarations under `plugins/<id>/agent.ts`. Build the agent tools separately with `bun packages/sdk/tools-build.ts agent-tools.json --agent-fixture`.

### Tool arguments in REST paths

For an API-key REST connection with an empty resource grant, declare
`http.get(API, "/agents/{agent_id}/runs/{run_id}", { argumentPath: true })`.
Declare both IDs as required strings on the tool. Leave `params` out of the plan.
The broker reads each placeholder from the same-named argument and accepts 1–128 ASCII letters, digits, underscores or hyphens. The reviewed path and HTTP method stay fixed. A write confirmation binds the resolved URL and body.

Use this only for identifiers within a connection whose entire resource set is shared. It cannot replace channel resource restrictions or admin-bound `routeFields`. See the [Cursor plugin](https://github.com/pmdroid/hoot/tree/main/extensions/cursor).

### Saved service links

Use `noteLinks` in `defineAccess` when a service has web URLs distinct from its API. For example, `noteLinks: { "https://web.example/items/{number}": "Work item" }` names one item page. The dashboard shows these patterns at install review, and a changed pattern needs a new review. A channel's **Tools & access** tab lists them under **App documentation** for apps shared with that channel. They grant no outbound HTTP access. Keep labels plain and declare only stable resource pages, never redirects, signed URLs, login flows or credentials.

Patterns use exact HTTPS origins and slash-separated paths. A placeholder matches one nonempty path segment, optionally after a literal prefix. Use `{number}` for decimal IDs. Patterns do not decide which links a channel's `MEMORY.md` keeps: memory is plain Markdown, and any URL without credentials stays in the document whether or not the app is installed, enabled or shared.

## Repository providers

Use `defineAccess` to declare a `repository` source alongside the approved origins and an API key or read-only OAuth credential. Hoot uses the saved plugin connection and its channel read grant to run the repository tools. A repository-only plugin can export `defineRepositoryTools` from its `tools.ts` and keep its setup operations under the `setup_` prefix.

```ts
repository: {
  origin: "https://code.example.org",
  revisionRoute: "/projects/{owner}/{repo}/default-commit",
  revisionPointer: "/commit/id",
  archiveRoute: "/projects/{owner}/{repo}/archive/{revision}",
}
```

Both routes are GET requests. The revision route binds `{owner}` and `{repo}`, and the archive route also binds the immutable `{revision}`. The revision is a 40- or 64-character hexadecimal commit ID. Use `revisionPointer` to read it from JSON or omit the pointer for a plain text response. Use `revisionAccept` to set the revision request's Accept header.

Declare `listing: { route: "/user/repos", namePointer: "/full_name" }` to offer `list_repositories`. Hoot sends `page` and `per_page` to the fixed route. Use `itemsPointer` when the array is nested. Hoot returns repository names allowed by the channel and uses the same credential to verify access when opening a snapshot.

The archive is a gzip-compressed tar with a single top-level directory. If the provider redirects archive requests, declare the exact HTTPS `redirectOrigin` in the source and in `origins`. Hoot follows the reviewed archive redirect with a credential-free request and keeps the results within the approved repository cache.
