# Apps settings API, version 1

The Rust host serves every plugin's [setup manifest](SETUP_MANIFEST.md) entry and its saved settings through one generic API. The Apps renderer (PAS-3917) needs no plugin-specific routes or components. [api.json](fixtures/setup/api.json) holds example requests and responses for the sample plugin. The Rust tests check that every example request is accepted, and that every example response has the same shape as a real one.

All routes need a dashboard session of a Hoot admin or the owner. `POST` routes also need the `x-csrf-token` header and a same-origin `Origin`, like the rest of the dashboard API. Bodies are JSON, at most 2 MiB. Every route takes an optional `?connection=` query parameter, the named connection of the plugin. It defaults to `shared` and matches `^[a-z0-9][a-z0-9_-]{0,47}$`. Connections never share values, secrets or credentials.

| Method and path                            | Purpose                                            |
| ------------------------------------------ | -------------------------------------------------- |
| `GET /api/apps/setup`                      | Every reviewed entry with its redacted settings    |
| `GET /api/apps/setup/{plugin}`             | One entry with its redacted settings               |
| `POST /api/apps/setup/{plugin}/options`    | One page of a dynamic dropdown                     |
| `POST /api/apps/setup/{plugin}/test`       | Run the connection test, optionally on unsaved keys |
| `POST /api/apps/setup/{plugin}/save`       | Validate and save the whole form                   |
| `POST /api/apps/setup/{plugin}/disconnect` | Delete this connection's settings and API keys     |

## Bundled shared connections

Linear, GitHub, Datadog and Sentry use the existing workspace revision and encrypted connection records. Only `shared` is available. Read `connected` independently of the revision. An entry may include `account`, `problem`, redacted client `forms` and `channels` with name, approved and active flags. A new connection always needs channel review. Rotating credentials for the same scope preserves channel choices.

Send `values` and `private` with a test to include the selected site and additional key fields. The API key candidate and the submitted private changes are rechecked on save. A page with `complete: false` has filtered or incomplete results. Never automatically select from a search, a partial result or a later page.

`POST /api/apps/setup/{plugin}/connect` takes `revision`, `schema_revision`, `auth`, `values` and optional credential `fields`. Omit fields to use an existing client. Encode PEM bytes as base64. Navigate to the same-origin `location` returned by the host. It checks the session and pending authorization before redirecting to the provider. The registered callback URLs remain unchanged. Disconnect removes the shared grant or installation binding. Client configuration can be deleted separately.

For installed public OAuth plugins with a reviewed `auth.oauth.registration`, echo the displayed `callback` in Connect. Hoot compares it to its own callback and never uses the submitted URL as a destination. Omit `fields` to keep a saved client or register one. To supply a verified manual client, confirm replacement first and send `reviewed_client: true` and `fields: { client_id }`. The response contains only the local login location. Automatic registration never grants channel access. See [MCP gateway setup](BUNDLES.md#connect-an-mcp-gateway) for recovery after an uncertain response.


## Reading settings

`GET /api/apps/setup` returns `{ version: 1, connection, plugins: [Plugin] }`. `GET /api/apps/setup/{plugin}` returns one `Plugin`:

```jsonc
{
  "setup": { … },          // the manifest entry, unchanged; setup.revision is the schema revision
  "active": true,          // false: listed, but this Hoot build cannot configure it
  "needs_review": false,   // saved against an older schema revision; save again
  "settings": {
    "revision": 3,         // 0 when nothing is saved; send it back with save and disconnect
    "schema_revision": "…",// the entry revision the values were validated against, or null
    "auth": "sample_agent_key", // the active auth choice, or null
    "values": { "branch": "main", … }, // non-secret values only
    "stored": { "webhookSecret": true }, // secret and file fields: stored or not, never the value
    "credentials": { "sample_agent_key": true } // API key choices: stored or not
  }
}
```

OAuth and GitHub App credentials keep their existing flows (`/api/settings/credentials`, `/api/linear/authorize`, `/api/github/authorize`), which preserve live grants, refresh tokens and installation bindings. Their state appears in `GET /api/settings` as before.

## Option discovery

`POST …/options` with `{ schema_revision, field, inputs?, query?, cursor?, candidate? }`:

- `field` is a `dynamicSelect` field id. `inputs` holds the pending values of the fields bound as its source inputs, keyed by **field id**. Every bound field must have a value, and no other keys are allowed.
- `query` is used only when the source has `search: true`. `cursor` is the opaque value from the previous page.
- `candidate` uses the unsaved credentials of a passed test instead of the stored ones.

The response is `{ options: [{ value, label, detail? }], cursor: string | null }`. A null cursor ends the list. The host plans the read with the plugin's planner, performs it with the stored credentials, and maps items as the manifest describes. Items without a string value or label, or whose value fails `value_pattern`, are dropped. For the host source `slack_channels`, the options are the approved Slack channels and there is no cursor.

## Connection test

`POST …/test` with `{ schema_revision, auth, fields? }`. Without `fields`, the stored credentials of that auth choice are tested. With `fields`, the unsaved API key fields are tested, for example `{ "api_key": "…" }`. A pass returns `{ ok: true }`, and for unsaved fields also `candidate` and `expires_in` (seconds). The candidate is valid for 5 minutes, only in the same dashboard session and on any replica. At most 8 can be pending per session. Use it with options and save. The fields are sealed in PostgreSQL and never returned.

## Saving

`POST …/save` with:

```jsonc
{
  "revision": 3,                 // settings.revision from the last read
  "schema_revision": "…",        // setup.revision from the last read
  "auth": "sample_agent_key",    // required when the entry declares auth choices
  "values": { … },               // every non-secret field shown; a missing field takes its default
  "private": { "webhookSecret": { "action": "keep" | "clear" | "replace", "value"?: "…", "name"?: "key.pem" } },
  "credentials": { "action": "keep" | "clear" | "replace", "fields"?: { "api_key": "…" } },
  "candidate": "…"               // or: save the credentials from a passed test
}
```

- A secret or file field missing from `private` is kept. `replace` needs `value`: text for secrets, base64 for files, plus `name` with an accepted extension for files. A hidden field ignores `replace` and keeps its stored value.
- `credentials` applies only to `apiKey` choices. Omit it to keep the stored key. Send either `credentials` or `candidate`, not both.
- The host validates every value against the entry again: kinds, lengths, ranges, patterns, choices, `visible_when` and required fields. Hidden values are dropped. Values of fields the entry no longer declares stay stored. Every selected dynamic option is checked again through its source with the new credentials, or against the approved channels.
- The response is the updated `Plugin`.

## Disconnect

`POST …/disconnect` with `{ revision }` deletes the connection's values, secret and file fields, and API keys. Bundled shared connections also revoke the local binding as described above.

## Errors

Every error is `{ "error": "<plain text>" }`. Provider responses, plugin exceptions and submitted values never appear in it.

| Status | Meaning                                                                         |
| ------ | ------------------------------------------------------------------------------- |
| 400    | Invalid request or value, unknown field, rejected or unavailable option          |
| 403    | Not an admin, or a missing or wrong CSRF token or origin                         |
| 404    | Unknown plugin                                                                  |
| 409    | Stale `revision` or `schema_revision`, an expired candidate, or an inactive plugin |
| 429    | More than 60 option pages and tests per admin per minute, or too many candidates  |
| 502    | The read failed, took longer than 10 seconds, or returned an invalid result      |

On 409, reload and show the new state. Do not resubmit automatically.

## Host reads

Option sources and connection tests run the plugin's planner in QuickJS for the plan and the projection only. The plugin never sees credentials. A host reader performs the read: the broker from PAS-3896 maps each approved read-only operation to its destination and attaches the credential. Only operations that the reviewed setup entry names as a source or as the test action can be run.
