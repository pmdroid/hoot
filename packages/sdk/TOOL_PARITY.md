# Tool parity

The three remaining provider migrations expose 24 public names for 24 planner operations. The Sentry plugin and its eight names were removed; Sentry is a native MCP connection.

| Migration | Public names | Channel access | Setup declaration and connection test |
| --- | ---: | --- | --- |
| Linear #37 | 10 | Seven with read access, including confirmed follows. Issue creation, comments and status changes need writer access. | `plugins/linear/setup.ts` offers OAuth or API keys and tests `setup_teams`. |
| Datadog #36 | 5 | Approved site, with separate alert and monitor lookups | `plugins/datadog/setup.ts` takes the site and API and application keys. It tests `setup_validate`. |
| GitHub #38 | 9 | Repositories accessible to the approved installation | `plugins/github/setup.ts` offers GitHub App installation and optional OAuth. It tests `setup_repositories`. |

[Setup parity](SETUP_PARITY.md) tracks activation separately. Setup reads never become model tools by virtue of appearing in the planner.

## Changes since the 40-tool baseline

- The document memory tools are `memory_read`, `memory_write`, `memory_append` and `memory_edit`. They operate on the active channel's single `MEMORY.md`. Mutations require the revision returned by read. Former entry, history and search tools are not callable. 17 host tools give 49 distinct names across configurations and at most 48 in one request.
- `wait` is a host tool for a bounded pause inside one turn. It is offered in interactive runs only, never in scheduled or watch runs. `check_run` runs one small script in the plugin jail. It is offered only where a dashboard admin turned on the channel's Quick checks permission and the jail is available, so, like `independent_review`, it stays out of the always-offered inventory.
- `artifact_revise` is a host tool that opens the newest posted version of the mockup in the current thread so the model can change it. It takes no arguments, returns the stored page as data and is gated like `artifact_render_png`: the current speaker asked for a visual and the channel has the Mockups permission. One stored mockup may be opened per run.
- [The inventory](fixtures/tool-parity.json) maps the 12 remaining active names from PR #17 under `renamed`; the five Sentry names left with the plugin. Only the new names are callable. Keep the same planner operation and serialized Action variant when renaming a tool. Bundled proposals store typed actions, so queued confirmations and retries do not need a name rewrite. Manifest aliases are for stored references only. They never bypass revision or grant checks.
- Keep the reviewed argument distinctions when editing descriptions. For example, GitHub uses a repository name without the owner, Datadog separates tags from search text, and Linear takes an issue key for a direct lookup. Use the plugin's current input schema and case files for exact limits.

## Changing a tool

Edit the plugin's TypeScript declarations and cases. Compare `bun packages/sdk/tools-build.ts /tmp/hoot-tools.json` with the inventory. Record each addition, removal or rename here and update the fixture in the same change. A second public name for an operation needs its own scope or distinct purpose. Keep former names out of prompts and guides. The inventory is test data. Rig reads the generated manifest.

Run `bun test packages/sdk plugins` and `cargo test agent::plugin`. The request tests compare descriptions, schemas, examples and guidance with the generated manifest. The memo fixture exercises QuickJS dispatch without a Rust binding. Run `make test-db` with DATABASE_URL pointing to disposable PostgreSQL for the worker and replica tests. A job pinned to a revoked grant stops before chat. Use a fresh turn to inspect the new offer.

[Skill references](fixtures/skill-references.json) pin the paths and public tool subsets of the bundled guides. The parity tests build the actual Markdown and exercise the SDK loader against scoped offers. The malformed-batch test uses a corrected follow-up turn. PAS-3935 owns automatic correction within a turn.
