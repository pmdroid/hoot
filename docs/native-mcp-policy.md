# Native MCP connection policy

A connection policy lets an administrator express, on a native MCP
connection, the argument and result checks that the bundled GitHub, Linear,
Sentry and Datadog plugins enforce in code. It applies to **reads only**.
Native connections still cannot run writes, and a policy cannot mark a tool
read-only or widen what an approval allows.

The policy is part of the catalog approval. Hoot seals it with the exact
tool selection, so changing it means revoking the approval, discovering the
tools again and approving again. Approvals saved without a policy keep their
existing behavior.

## Where to set it

In **Apps → Connections**, discover the tools, include and mark the reads,
then paste the policy into **Connection policy (JSON, optional)** before
**Save tool access**. Leave it empty for no policy.

The approval API accepts the same object as an optional `policy` field beside
`revision`, `fingerprint`, `selection` and `read_only` in
`POST /api/apps/mcp-connections/{id}/approval`. A successful response returns
the saved `policy` next to the approval receipt.

## Format

```json
{
  "tools": {
    "*": {
      "arguments": [{ "pointer": "/owner", "required": true, "one_of": ["octo-org"] }],
      "result": { "reject_binary": true }
    },
    "get_file_contents": {
      "arguments": [{ "pointer": "/path", "deny": [".env", "*.pem"] }],
      "result": { "max_text_bytes": 20000 }
    }
  }
}
```

- `tools` maps `"*"` (every approved read) or the name of a selected tool
  marked read-only to a tool policy. Both the `"*"` entry and the tool's own
  entry apply to a call.
- A tool policy has `arguments` (a list of argument rules) and an optional
  `result` rule.
- An argument rule has `pointer`, `required`, `one_of` and `deny`.
- A result rule has `drop`, `max_text_bytes` and `reject_binary`.

Every field is optional. Unknown fields are rejected.

### Argument rules

Hoot checks argument rules after the reviewed input schema and before it
contacts the server. A denied call never reaches the server, and the error
does not repeat the argument or the pattern.

- `pointer` is an [RFC 6901](https://www.rfc-editor.org/rfc/rfc6901) JSON
  pointer into the arguments, such as `/path` or `/filters/0/project`. A `*`
  segment matches every array item or object value, so `/files/*/path`
  checks the `path` of every entry. `""` is the whole arguments object.
- If the pointer matches nothing, the rule passes, unless `required` is true.
- `one_of` lists the exact allowed JSON values. Every matched value must
  equal one of them. Comparison is exact, including case and type.
- `deny` lists case-insensitive patterns, where `*` matches any run of
  characters (including `/`) and `?` matches one character. Each matched
  string, or each string in a matched array, is normalized: lowercased,
  backslashes turned into slashes, `%2e`, `%2f`, `%5c` and `%25` decoded
  (repeatedly), and empty and `.` segments removed. The value is denied if
  it has a `..` segment, or if any pattern matches the whole normalized value
  or its last segment. A matched value that is not a string, or an array
  item that is not a string, is denied.

### Result rules

Hoot still checks the raw result for a reflected credential, an incomplete
result and a tool error first. It then removes protocol metadata and
non-text content, and applies the result rule:

- `drop` lists JSON pointers (each starting with `/`, `*` segments allowed)
  removed from the structured content, and from each text item that parses
  as JSON. Text that is not JSON is unchanged.
- `reject_binary` rejects the result when any released text or structured
  string contains NUL or another control character other than tab, line feed
  and carriage return.
- `max_text_bytes` releases a window of the text instead of rejecting a large
  result. The window counts the text's bytes as released in JSON, including
  escapes, so it never splits a character. Omitted text is replaced by a
  plain `[Hoot shortened this result: N bytes omitted]` line. If structured
  content would still push the release over 32 KiB, Hoot replaces it with
  `null` and adds a line saying so.

Without `max_text_bytes`, a result over 32 KiB is rejected, as before. With
it, Hoot accepts up to 256 KiB from the server for that one call and still
releases at most 32 KiB. The limits are fixed by Hoot and cannot be chosen by
the server or the model.

When `"*"` and a tool entry both have a result rule, Hoot uses the stricter
combination: both `drop` lists, `reject_binary` if either sets it, and the
smaller `max_text_bytes`.

## Limits

| Item | Limit |
| --- | --- |
| Tool entries | 64 |
| Argument rules per tool | 32 |
| `drop` pointers per result rule | 32 |
| `deny` patterns per rule | 64, each 1 to 128 characters |
| `one_of` values per rule | 256, each at most 1 KiB as JSON |
| Pointer length | 256 characters; empty or starting with `/` (`drop` must start with `/`) |
| `max_text_bytes` | 1024 to 30000 |

The whole approval, policy included, must still fit the existing approval
size limit.

## Examples

Use the tool and argument names from the catalog you reviewed. The names below
are examples.

**Repository pinning (GitHub).** Allow only one organization and two
repositories for every read:

```json
{
  "tools": {
    "*": {
      "arguments": [
        { "pointer": "/owner", "required": true, "one_of": ["octo-org"] },
        { "pointer": "/repo", "required": true, "one_of": ["hoot", "docs"] }
      ]
    }
  }
}
```

A read without `owner` and `repo`, such as a cross-repository code search, is
denied by this policy. Put such rules on the tools that take those arguments
if the connection also needs other reads.

**Secret paths and binary files (GitHub).** Refuse credential files and
repository metadata, and reject binary content:

```json
{
  "tools": {
    "get_file_contents": {
      "arguments": [
        {
          "pointer": "/path",
          "deny": [
            ".env", ".env.*", "*.pem", "*.key", "*.p12", "id_rsa*", "id_ed25519*",
            ".npmrc", ".git", ".git/*", "*/.git/*"
          ]
        }
      ],
      "result": { "reject_binary": true, "max_text_bytes": 20000 }
    }
  }
}
```

**Project and environment pinning (Sentry).** Keep queries in one project and
environment:

```json
{
  "tools": {
    "search_issues": {
      "arguments": [
        { "pointer": "/organizationSlug", "required": true, "one_of": ["example-org"] },
        { "pointer": "/projectSlug", "required": true, "one_of": ["web"] },
        { "pointer": "/environment", "one_of": ["production"] }
      ]
    }
  }
}
```

**Dropping log bodies (Datadog).** Release log metadata without the message
bodies or attributes:

```json
{
  "tools": {
    "search_logs": {
      "result": { "drop": ["/logs/*/message", "/logs/*/attributes"] }
    }
  }
}
```

**Result windowing (any provider).** Release a bounded window instead of
failing on a large read:

```json
{ "tools": { "*": { "result": { "max_text_bytes": 16000 } } } }
```

## What a policy does not do

- It does not enable writes or approval-gated actions on a native connection.
- It does not replace channel grants, workspace egress rules or credential
  scope. Keep the provider credential as narrow as the policy.
- It does not change an existing approval. Revoke and approve again to add or
  change a policy.
- It is not a parser for each provider's query language. Pin structured
  arguments where the tool has them, and test denials in staging as the
  [cutover checklist](native-mcp-cutover.md) describes.
