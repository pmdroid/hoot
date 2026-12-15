# Linear execution and upgrade boundaries

The SDK builds the GraphQL documents from `documents.ts` through `access.ts`. QuickJS selects a document by name and supplies variables. The broker checks the reviewed origin, credential destination, operation class and request position. The host can run a mutation only at position zero of a confirmed action. The requester consumes the saved proposal before I/O. A timeout requires reconciliation in Linear.

The only accepted resource is the shared workspace. The plugin resolves an explicit project before searching or creating, checks the returned project after a mutation and requires an explicit null for unassigned issues. A team-only creation requires a team key. A watch compares its saved issue ID and project with the new observation before reporting a state or linked pull request.

## Host inventory

| Area | Responsibility after this change |
| --- | --- |
| Rig and prompts | The ten names, inputs and guidance come from `tools.ts`. The catalog resolves the standalone lookup and saved action operations through the access manifest. The existing skill declarations separate discovery, drafting and following. |
| Worker and policy | Live membership, scope revision, approved grants and requester checks stay in the host. `worker/http.rs` distinguishes existing connections from the new credential vault. The stored workflow path uses the existing provider trait and the broker's plan validator. |
| Compatibility | `tools.rs` still defines the legacy wire types and validates persisted actions. `access.ts` declares the workspace scope, the lookup argument and the read that returns the organization ID. The shared host checks both keys against that identity. Fixed text commands in `agent/apps.rs` and `actions.rs` and the queue's watch lifecycle still use legacy types. The plugin now formats previews and decides when a watch completes. |
| Setup | The shared loader opens existing encrypted reader and optional writer keys or OAuth tokens in place. The registered callback path and pending dashboard session format stay unchanged. Refresh uses the credential row lock and cannot widen consent. A narrower grant disables writes. Generated setup uses the same shared target and saved channel approvals. |

No SQL change, credential rotation or reconnection is required. Rollback uses the same proposal and watch JSON. Keep the existing channel approval when upgrading. Removing the plugin directory before a build removes its generated tools, skills, auth, access and setup entries. The host also drops its callback and guide routes. Existing credentials stay encrypted for a rollback.
