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

A new service needs an explicit host operation policy and Rig registration. This contract does not allow arbitrary uploads, network destinations, self-declared write approval or access to OAuth tokens.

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
