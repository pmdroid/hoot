# Changelog

## Unreleased

Draft release notes. Not yet published. Follow [RELEASING.md](RELEASING.md) to choose the version, then publish.

### Added
- Bun CLI for scaffolding, testing and building versioned portable HTTP plugin archives.

- `@pmdroid/hoot/setup`: describe a plugin's whole Apps entry in TypeScript, so new plugins need no dashboard code. It covers the card text, setup guide, auth choices, ordered settings sections, text, number, secret, file, boolean and select fields, searchable dynamic dropdowns that depend on other fields, the host's Slack channel picker, visibility conditions, safe defaults and connect, test, rotate and disconnect actions.
- `setupManifest()` emits a deterministic, versioned (`version: 1`) JSON manifest. `defineSetup()` rejects duplicate ids, unknown references, dependency cycles, unsupported properties, markup, URLs and unsafe defaults, including any default on a secret or file.
- `auth.apiKey()` declares a single write-only API key.
- `@pmdroid/hoot/identity`: the plugin id and operation rules shared by planners, `tools.json` and the setup manifest, the `OperationRef` shape `{ plugin, revision, operation }` and `operationKey()` / `parseOperationKey()` for the host's `<plugin>/<operation>` keys. Each setup entry carries a deterministic SHA-256 `revision`, and `operationRefs()` lists the planner operations its dropdowns and connection test use.
- Fixtures: a sample agent plugin with an API key, an organization → repository dropdown, an `autoCreatePR` toggle and a channel picker, plus example option-source exchanges.

### Changed

- `auth-build.ts` discovers every reviewed `plugins/<id>/auth.ts` instead of importing a fixed list. A module default-exports one form or an ordered array. `auth.json` lists forms in plugin directory order.

### Unchanged

- `auth.oauth2`, `auth.githubApp`, `authManifest`, the tools API and the planner contracts work as before. Existing declarations need no changes.

## 0.1.1

- Ship the compiled `auth` and `tools` entry points.
