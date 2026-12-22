# Native MCP connection policy

A connection policy lets an administrator express, on a native MCP
connection, the argument and result checks that the bundled GitHub, Sentry
and Datadog plugins, and the retired Linear plugin, enforce in code. Argument rules apply to every
approved tool, reads and writes. Result rules apply to reads; a write's
result is always released through a fixed text window (see
[Writes](#writes)). A policy cannot mark a tool read-only, turn on writes or
widen what an approval allows.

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

- `tools` maps `"*"` (every approved tool) or the name of a selected tool to
  a tool policy. Both the `"*"` entry and the tool's own entry apply to a
  call.
- A tool policy has `arguments` (a list of argument rules) and an optional
  `result` rule.
- An argument rule has `pointer`, `required`, `one_of` and `deny`.
- A result rule has `drop`, `max_text_bytes` and `reject_binary`. An entry
  for a write tool cannot have one. A `result` rule on `"*"` applies to reads
  only.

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

## Several connections in one channel

A channel can share up to 16 approved connections. Each grant has its own
approval, write switch and policy; a policy applies only to its own
connection's tools. The model sees each tool as
`mcp_native_<tool>_<12 hex digits>`, where the digits are a hash of the
connection id and the server's exact tool name. The name stays the same when
another connection is shared, two servers with a tool called `search` get two
different names, and a native tool is never offered under the name of an
installed or built-in tool. Each read and write uses only its own
connection's credential, and Hoot logs the connection id with every call.

A run pins every grant that was live when it started. Removing one grant
stops that connection's next call in a running turn without affecting the
others. Before an answer is posted, Hoot checks again every grant whose data
the answer used, and drops the answer if any was removed.

## Writes

A selected tool that is not marked read-only is an approved write. Writes
run as the connection's shared account (its header credential, or none for
a keyless server), never as the person who asked.

- A write is offered only where the channel's native grant for that
  connection has **Allow approved writes** turned on. Existing grants have it
  off. A channel that shares several connections has one grant, and one
  switch, per connection.
- It runs only for a person's request, not a scheduled or watch run.
- In a turn where a native MCP read or write result, or an imported MCP
  reference, has already entered the run, the write can still be proposed, so
  a look-up and a create work in one turn. It then always waits for the
  requester to confirm the exact call on a card, even if the channel's write
  policy exempts that tool. Plugin writes, visuals and staged changes stay
  unavailable in such a turn.
- It needs the requester's confirmation by default. It runs without a
  confirmation card only where the channel's saved write policy (**Channel
  actions**) lists its key, `native-mcp/{approval id}/{tool}`, as an
  exception. A channel that never saved a policy, or one whose policy lets all
  (plugin) writes run without asking, still asks for every native write. The
  key names the approval, so a new approval never inherits an exception listed
  for an earlier one.
- Once other outside content has entered the run, such as earlier thread
  messages or a plugin read, the write asks again unless its key is also
  excepted for that (see
  [channel write approvals](slack.md#channel-write-approvals)).

Before Hoot shows the confirmation or runs the write, it checks the reviewed
input schema and the policy's argument rules. A denied write is never shown or sent. The
confirmation shows the exact arguments, and Hoot binds it to the channel,
requester, grant, approval, connection revision, catalog fingerprint, tool
and an exact hash of the arguments. If any of these changed when the person
confirms, Hoot aborts without contacting the server.

On confirmation, Hoot checks the grant, network rules and catalog
fingerprint again on a fresh connection, then sends the call exactly once.
If the server answers with a tool error, the write is recorded as failed.
If the connection breaks, times out or the answer is incomplete after the
call was sent, Hoot records the outcome as uncertain, tells the person it
may or may not have happened, and never retries it.

A write's result is released as text only, through a fixed 8 KiB window,
with non-text content removed. A reflected credential, or a grant revoked
while the call ran, withholds the result but does not change the recorded
outcome.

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
bodies or attributes. The pointers depend on the result shape the server
returns, so check a real result in staging before relying on them:

```json
{
  "tools": {
    "search_datadog_logs": {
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

## Identity: system accounts by default

A native connection acts as its own shared account: the header credential an
administrator saved, or no credential for a keyless server. Reads and writes
both run as that account, so create and update operations appear as the
connection's bot or service user, not as the person who asked. A write never
uses a personal sign-in and never falls back between a person and the shared
account. Scope the shared credential to what the channel may change.

The exception is acting as the requester. Today that is the Linear plugin's
path where a person assigns or delegates an issue to an agent, which must
happen as that person. Keep that path on the Linear plugin.

## What a policy does not do

- It does not enable writes. The channel's write switch and write policy
  decide whether a write runs and whether it needs the person's
  confirmation.
- It does not make a write act as the person. Native writes always use the
  connection's shared account.
- It does not replace channel grants, workspace egress rules or credential
  scope. Keep the provider credential as narrow as the policy.
- It does not change an existing approval. Revoke and approve again to add or
  change a policy.
- It is not a parser for each provider's query language. Pin structured
  arguments where the tool has them, and test denials in staging
  before you switch over.
