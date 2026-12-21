# Apps setup manifest, version 1

`setup.json` is what the Rust host (PAS-3916) loads and serves, and what the Apps renderer (PAS-3917) draws. `defineSetup` in [setup.ts](setup.ts) produces it. This file describes the JSON. The [README](README.md#declaring-apps-setup) describes the authoring API. [SETTINGS_API.md](SETTINGS_API.md) describes the host's HTTP API for reading, testing and saving settings.

The output is deterministic. Plugins are sorted by id, object keys are sorted, arrays keep their declared order and the file ends with a newline. Optional keys are omitted, never `null`.

```jsonc
{
  "version": 1,
  "plugins": [
    {
      "id": "sample_agent",              // planner id, ^[a-z][a-z0-9_]{0,47}$
      "revision": "d1f1…",               // SHA-256 hex of this entry without "revision"
      "display_name": "Sample Agent",
      "icon": { "path": "M12 1L23 12L12 23L1 12Z", "color": "#8056E5" },
      "summary": "…",
      "category": "agents",              // agents | code | issues | observability | other
      "guide": ["Step one.", "…"],       // 1–8 plain-text steps
      "auth": [AuthChoice],              // 0–4, display order
      "sections": [Section],             // 0–12, display order
      "sources": [Source],               // sorted by id
      "actions": [Action]                // connect?, test?, rotate?, disconnect
    }
  ]
}
```

**AuthChoice:** `{ id, kind, label, description?, fields, oauth? }`. `kind` is `oauth2`, `githubApp` or `apiKey`. `fields` match the `auth.json` forms exactly: `{ name, label, kind: "text" | "secret" | "file", max_bytes, accept? }`. `apiKey` has one field named `api_key` of kind `secret`. For opt-in public clients, `oauth` contains the reviewed `registration`, `scopes` and `write_scopes` from access. Hoot supplies the callback in the setup response. Authorization and token endpoints and OAuth parameters stay out of setup.

**Section:** `{ id, title, description?, fields: [Field] }`.

**Field:** every field has `id`, `kind`, `label`, `required` and optional `help` and `visible_when`. Field ids are unique across the plugin.

| `kind`          | Extra keys                                                                               |
| --------------- | ---------------------------------------------------------------------------------------- |
| `text`          | `min_length`, `max_length` (≤ 4096), `multiline`, `pattern?`, `placeholder?`, `default?` |
| `number`        | `min`, `max`, `integer`, `default?`                                                      |
| `secret`        | `max_bytes` (≤ 65536). Never a default                                                   |
| `file`          | `accept` (extensions such as `.pem`), `max_bytes` (≤ 1 MiB). Never a default             |
| `boolean`       | `default` (always present). `required` is always `false`                                 |
| `select`        | `choices: [{ value, label, help? }]`, `multiple`, `default?` (single-value selects only) |
| `dynamicSelect` | `source`, `inputs: { input: fieldId }`, `multiple`, `host?: true`. Never a default       |

`dynamicSelect` with `"host": true` names a host-owned source. The only one in version 1 is `slack_channels`, the host's picker of approved Slack channels. It has no inputs. A `pattern` must match the whole value. It uses no lookaround or backreferences, so JavaScript and Rust's `regex` crate agree.

**visible_when:** one of `{ field, equals }`, `{ field, one_of }` or `{ auth: [choiceId] }`. A hidden field is not required, and the host ignores and does not store its value. `equals` is a boolean for boolean fields and a declared choice value for selects.

**Source:** `{ id, operation, inputs: [name], search, page_size, item: { value, label, detail? }, value_pattern? }`. The host runs the named planner operation only if it approves that operation as a read for option discovery. Arguments are the bound inputs, `limit` (= `page_size`), `query` when `search` is true and the user typed something, and `cursor` for later pages. The operation returns `{ items: [object], cursor?: string }`. An item becomes `{ value: item[value], label: item[label], detail?: item[detail] }`. Items whose value is not a string, or fails `value_pattern`, are dropped. A missing cursor ends the list. Dependent dropdowns stay disabled until every input has a value. When an input changes, the dropdown clears. [options.json](fixtures/setup/options.json) lists example exchanges, and the Bun tests replay them against the sample planner.

**Action:** `{ id, label, operation?, confirm? }`. `test` carries the read `operation`. `rotate` and `disconnect` may carry confirmation text, and `disconnect` always does. How `connect` works depends on the active auth choice: an OAuth redirect for `oauth2`, saving the form and installing the App for `githubApp`, and saving the key for `apiKey`.

## Plugin identity and operation references

The setup manifest uses the same plugin identity and operation names as `tools.json` and the planner, all validated by [identity.ts](identity.ts):

- `id` is the plugin id: the `plugins/<id>` directory, the planner id, the `tools.json` provider id and the tool name prefix. Setup discovery refuses a `plugins/<id>/setup.ts` that declares another id.
- Each `sources[].operation` and the `test` action's `operation` is an operation the plugin's planner lists, exactly as a `tools.json` tool's `operation` is. Option reads and connection tests run through the same planner and the same host approval as tool calls.
- `revision` is a SHA-256 of the canonical entry without `revision`, so every build and replica computes the same value. `setupManifest` refuses an entry whose revision does not match.

Together these form an `OperationRef`, `{ plugin, revision, operation }`. `operationRefs(entry)` lists every reference an entry makes, and `operationKey(plugin, operation)` gives the host's `<plugin>/<operation>` binding key, the same form as `host` in [tool-cases.json](fixtures/tool-cases.json). The versioned invocation from PAS-3921 carries the same `plugin` and `operation`. An option read or test carries the setup `revision`, and the host refuses a reference to a revision it has not loaded. Saved settings record the revision they were validated against, so a schema change can require them to be validated again.

## Host and renderer obligations

- Render every string as text. Display registration URLs as text. The manifest has no HTML, scripts or component names. Hosts should still escape.
- Treat secret and file fields as write-only. Show only whether a value is stored. Leaving a field empty keeps the stored value, and clearing or replacing it is an explicit action.
- Fail closed. Refuse a manifest with an unknown `version`, refuse a plugin entry with an unknown field `kind`, condition shape, auth `kind`, action `id` or host source, and report the error instead of skipping it.
- Validate every saved value on the server against the same constraints, including `visible_when`, choices, patterns and dynamic options checked again through the source.

## Host API for the Apps renderer

The dashboard draws every Apps card and setup screen from this manifest with one generic renderer ([ui/src/AppSetup.tsx](https://github.com/pmdroid/hoot/blob/main/ui/src/AppSetup.tsx)). It has no per-plugin code, so a plugin with supported fields appears without a dashboard change. The renderer and the Rust settings host (PAS-3916) share the contract below. [apps-api.json](fixtures/setup/apps-api.json) holds example exchanges, and the browser tests in `ui/tests/apps.spec.ts` replay them against this directory's manifest. Every route requires a Hoot owner or admin, and every POST needs the dashboard CSRF header. Errors are `{ error, field? }` in plain text, where `field` names the setup or credential field to mark.

| Route                            | Request                                                                | Response                                                                                                                                                   |
| -------------------------------- | ---------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/apps`                  | none                                                                   | `{ manifest, connections: { <id>: Connection } }`. A plugin with no entry is not set up.                                                                   |
| `POST /api/apps/<id>/test`       | `{ revision, auth, credentials? }`                                     | `{ message, draft? }`. Omit `credentials` to test the stored ones. `draft` is a short-lived handle to tested, unsaved credentials.                         |
| `POST /api/apps/<id>/options`    | `{ revision, field, inputs, query?, cursor?, draft? }`                 | `{ options: [{ value, label, detail? }], cursor? }`. 403 means the connection cannot read the source. Host sources use the same route.                     |
| `POST /api/apps/<id>/save`       | `{ revision, settings_revision, auth, values, credentials?, secrets }` | `{ connection }`. `settings_revision` is null for initial setup. 409 means another save or a new revision came first.                                      |
| `POST /api/apps/<id>/connect`    | `{ revision, settings_revision, auth }`                                | `{ location }`, a same-origin path that starts the OAuth redirect or App installation. The callback returns to `/?app=<id>&connect=connected` or `failed`. |
| `POST /api/apps/<id>/disconnect` | `{ revision, settings_revision }`                                      | 204                                                                                                                                                        |

**Connection:** `{ status: "connected" | "attention", setup_revision, settings_revision, auth?, account?, problem?, values, labels?, stored, channels }`. `values` holds only non-secret fields: numbers stay numbers, and multiple selects are arrays. `labels` maps a field id and a saved dynamic value to its display label. `stored` lists credential and secret or file field names that have a value, never the value itself. `channels` is `[{ id, name, access: "approved" | "pending" }]`. Saving never adds or approves a channel.

**Saving write-only fields:** `credentials` replaces every field of the chosen auth choice, and leaving it out keeps the stored credentials. `secrets` maps a section secret or file field to `{ replace: value }` or `{ clear: true }`, and leaving a field out keeps its value. Files are base64. The renderer leaves hidden fields out of `values`.

## Compatibility and installed bundles (PAS-3897)

Version 1 serves reviewed plugins built into the Hoot binary. Installed bundles from PAS-3897 will carry the same entry, one plugin per bundle, beside their `tools.json` entry and planner. They need no new format.

- Within version 1, changes are additive only: new optional keys, new categories, new host sources and new field kinds. A host or renderer that does not recognise something fails closed, as described above. Removing or renaming a key, or changing what one means, requires `version: 2`. The host must keep reading version 1.
- A bundle's entry must have the same id as its planner and its tool provider. Its sources and test action must bind operations the host has approved for that plugin. An installed plugin cannot add host sources or choose network destinations.
- Field, section, source and auth choice ids are stable storage keys across plugin versions. A bundle update that removes a field leaves its stored value unused but in place, so a rollback can recover it.
- The SDK package exports `SETUP_MANIFEST_VERSION`, `SETUP_LIMITS`, `HOST_SOURCES` and `CATEGORIES`, so an authoring CLI can validate bundles with the same code the bundled build uses.

## Host-owned notification setup

An entry can optionally include one `notification_setup` object. The supported
protocol is `paws_project_webhook_v1`. `origin_operation` names a reviewed,
read-only HTTPS HTTP operation of the installed app; Hoot uses its origin, not
its route, runtime credentials, or planner code. The host owns the protocol's
fixed redemption endpoint and signs no customer data. Notification setup
does not require a plugin authentication form or other settings fields.

The renderer uses plain-text `title`, `description`, `instructions` and optional
`action_credentials_label`. This declaration cannot supply an endpoint, script,
bearer token, webhook signer or browser action. The host stores setup secrets
outside the plugin, and a plugin cannot read or handle them. The host must be
updated before installing an archive with the new optional declaration.
