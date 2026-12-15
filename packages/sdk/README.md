# Hoot plugin SDK

Install with `npm install @pmdroid/hoot` or `bun add @pmdroid/hoot`. The package ships ESM JavaScript and TypeScript declarations.

```ts
import { definePlugin } from "@pmdroid/hoot";

export default definePlugin({
  id: "sample",
  run: ({ args }) => ({ done: { data: args, link: "" } }),
});
```

This first interface supports trusted, bundled GraphQL integrations. A service exports a default `definePlugin({ id, run })` from `plugins/<id>/index.ts`. See the [fixture](https://github.com/pmdroid/hoot/blob/main/packages/sdk/index.test.ts) for a complete operation.

A synchronous run receives the operation, JSON arguments and previously fetched results. Return one request or a final summary. The host validates each request, adds credentials and performs network I/O outside QuickJS. It reruns the planner with the result appended. Derive every step from input. Avoid clocks, random values, mutable state, promises and browser or Node APIs.

From the Hoot repository root, use Bun 1.3 to run `bun test packages/sdk` and build with `bun packages/sdk/build.ts <id> <output.js>`. The output is a single script defining `globalThis.hootRun`. Only build reviewed source. Bundling does not type-check TypeScript or guarantee QuickJS compatibility. Exercise the final bundle in the Rust tests.

A new service needs an explicit host operation policy and Rig registration. This contract does not allow arbitrary uploads, network destinations, self-declared write approval or access to OAuth tokens.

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
