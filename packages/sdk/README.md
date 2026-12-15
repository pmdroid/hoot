# Hoot plugin SDK

This first interface supports trusted, bundled GraphQL integrations. A service exports a default `definePlugin({ id, run })` from `plugins/<id>/index.ts`. See the [fixture](index.test.ts) for a complete operation.

A synchronous run receives the operation, JSON arguments and previously fetched results. Return one request or a final summary. The host validates each request, adds credentials and performs network I/O outside QuickJS. It reruns the planner with the result appended. Derive every step from input. Avoid clocks, random values, mutable state, promises and browser or Node APIs.

Use Bun 1.3 to run `bun test packages/sdk` and build with `bun packages/sdk/build.ts <id> <output.js>`. The output is a single script defining `globalThis.hootRun`. Only build reviewed source. Bundling does not type-check TypeScript or guarantee QuickJS compatibility. Exercise the final bundle in the Rust tests.

A new service needs an explicit host operation policy and Rig registration. This contract does not allow arbitrary uploads, network destinations, self-declared write approval or access to OAuth tokens.
