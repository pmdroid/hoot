# Hoot plugin SDK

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

From the Hoot repository root, use Bun 1.3 to run `bun test packages/sdk` and build with `bun packages/sdk/build.ts <id> <output.js> [entry.ts]`. The entry defaults to `plugins/<id>/index.ts` and must be inside the repository. The output is a single script defining `globalThis.hootRun`. Only build reviewed source. Bundling does not type-check TypeScript or guarantee QuickJS compatibility. Exercise the final bundle in the Rust tests.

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

The Rust host in [rest.rs](https://github.com/pmdroid/hoot/blob/main/src/providers/rest.rs) enforces the same contract. Each provider lists its approved operations, option names and largest `limit`. The host rejects other operations before running the plugin. It also rejects mismatched or extra steps, unapproved options, nested values, out-of-range limits and malformed summaries. The provider module chooses the endpoint from the validated options and adds credentials. It sends a GET with the shared retry policy and a response ceiling of at most 1 MiB. Some APIs accept a read-only search only as a POST with a JSON body. For these, the provider calls `rest::search`, which accepts only POST requests to paths ending in `/search` and applies the same retries and ceiling. [Datadog](https://github.com/pmdroid/hoot/blob/main/plugins/datadog/index.ts) uses it for log and span searches. It also builds the evidence link. A plugin cannot pick a URL, read a credential, add a second request or supply a link. [GitHub](https://github.com/pmdroid/hoot/blob/main/plugins/github/index.ts) keeps its own 2 MiB fetch ceiling. Its host removes patches and API links, then refuses anything still above 1 MiB before running the plugin. GraphQL plugins such as Linear keep using `request` steps.

## Adding a bundled plugin

`build.rs` bundles only the ids listed in `PLUGINS`. In the same pull request that adds `plugins/<id>/index.ts`:

1. Append `"<id>"` to `PLUGINS` in `build.rs`.
2. Load the bundle in the provider's Rust module with `include_str!(concat!(env!("OUT_DIR"), "/<id>.js"))`.
3. Declare the provider's `rest::Spec` list and call `rest::Read::plan`, `rest::fetch` and `Read::finish`. [Sentry](https://github.com/pmdroid/hoot/blob/main/src/providers/sentry.rs) is the reference REST provider.
4. Add Bun tests beside the plugin and Rust tests that run the built bundle.

Each pull request then builds without waiting for other providers. Test-only bundles go in `FIXTURES` with an explicit entry path.

## Declaring tools and provider instructions

The model-facing metadata for a provider lives in `plugins/<id>/tools.ts`, next to the planner. Import it from `@pmdroid/hoot/tools`. This module uses Zod and runs only in Bun at build time. Never import it from `index.ts`, so neither Zod nor schema generation enters a QuickJS bundle.

```ts
import { defineTools, tool, z } from "@pmdroid/hoot/tools";
import plugin from "./index";

export default defineTools({
  plugin,
  displayName: "Sample",
  description: "Open items from the sample service.",
  instructions: "Prefer small limits and say when results are partial.",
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
```

- `name` is local. The advertised name is `<provider>_<name>`, at most 64 characters.
- `description` says when to use the tool and which tool to use instead, in up to 600 characters. Do not add an example yourself.
- `input` must be a `z.strictObject`. Every field needs `.describe()` and the constraints the host enforces: ranges, patterns, choices and which fields are optional. Transforms, defaults, dates and other values JSON Schema cannot express are rejected.
- `example` is checked against the schema. The manifest appends `Example arguments: {...}` to the description Rig sends, because models often ignore JSON Schema `examples`.
- `access` is `read` or `write`. A write still needs the host's confirmation and receipt. Declaring it does not grant it.
- `capabilities` names the host connections or permissions that enable the tool, such as `datadog` or `writer`.
- `operation` binds the tool to a planner operation. It stays stable when the advertised name changes. `defineRestPlugin` lists its operations automatically. A GraphQL plugin passes `operations` to `definePlugin`.
- `legacy` maps former advertised names to a current local name. The host accepts them from stored proposals and replays but never advertises them.
- `instructions` are optional, at most 1,500 characters. Hoot appends them after its own instructions only in runs that offer at least one of this provider's tools.
- `writeInstructions` are optional guidance about write tools. Hoot adds them only when a write tool is enabled, so connections without any write tool never see them. A confirmed proposal such as Linear's follow counts as a write, so phrase the guidance to stay true when only some write tools are offered.
- A standalone lookup name such as `linear_issue` belongs to its host lookup. A provider may declare it only bound to that lookup (`linear/issue`), so the name never changes meaning.

Hoot checks each declaration when it loads the manifest and refuses to start if any check fails: the provider and `<provider>/<operation>` binding must be approved, names must be unique and not host-owned, capabilities must be host gates, `access` must match whether the bound operation needs confirmation, the example must pass both the schema and the host's own validation, and schemas may use only `type`, `description`, `properties`, `required`, `additionalProperties: false`, string `minLength`, `maxLength`, `pattern` and `enum`, and numeric `minimum` and `maximum`. At each call the host checks the arguments against the schema and its own rules, then checks the channel's current connections and policy.

`defineTools` throws on duplicate or reserved names, host-owned provider ids such as `slack`, unknown operations, invalid schemas, unsupported access modes, missing descriptions, mismatched examples and oversized text. A plugin without `tools.ts` keeps building unchanged.

`build.rs` runs [tools-build.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/tools-build.ts), which loads every `plugins/<id>/tools.ts` and writes `$OUT_DIR/tools.json`. Adding or changing a tool does not require editing a list in Rust. The provider id must match the directory. The manifest is versioned and deterministic. It contains ids, prose, JSON Schemas, examples, bindings and legacy names. It never contains credentials, runtime data or code. Inspect it with `bun packages/sdk/tools-build.ts /tmp/hoot-tools.json`.

The bundled [Linear](https://github.com/pmdroid/hoot/blob/main/plugins/linear/tools.ts) declarations have their own [tool-cases.json](https://github.com/pmdroid/hoot/blob/main/plugins/linear/tool-cases.json) is checked the same way, and the Rust tests in `src/agent/plugin/tests/linear.rs` compare the bundled tools and guidance with what Rig sends to the model.

The bundled [Datadog](https://github.com/pmdroid/hoot/blob/main/plugins/datadog/tools.ts) REST declarations and the [GraphQL](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/graphql/tools.ts) fixture show complete declarations. [tool-cases.json](https://github.com/pmdroid/hoot/blob/main/packages/sdk/fixtures/tool-cases.json) lists arguments that the Bun tests check against the generated schemas and the Rust tests check against host validation. Add cases there when you change a constraint.

## Declaring app authentication

Place authentication declarations in a separate `plugins/<provider>/auth.ts` module. The Bun build imports reviewed modules from [auth-build.ts](https://github.com/pmdroid/hoot/blob/main/packages/sdk/auth-build.ts) and emits JSON for the Rust host. Keep declarations separate from the QuickJS planner so the planner never handles authentication material.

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

New OAuth registrations default to PKCE and space-separated scopes. The host adds `writeScopes` to the base scopes only when writes are enabled. [Linear](https://github.com/pmdroid/hoot/blob/main/plugins/linear/auth.ts) retains its existing app actor and comma-separated scopes. Leave client values, callback URLs, state and PKCE challenges to the host.

Register the declaration in `packages/sdk/auth-build.ts` and review the provider endpoints and permissions in the Rust host before enabling a service. A declaration alone cannot authorize network requests. Inspect the resulting public metadata with `bun packages/sdk/auth-build.ts /tmp/hoot-auth.json`.
