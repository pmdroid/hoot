# Linear execution and upgrade boundaries

The SDK builds the GraphQL documents from `documents.ts` through `access.ts`. QuickJS selects a document by name and supplies variables. The broker checks the reviewed origin, credential destination, operation class and request position. The host can run a mutation only at position zero of a confirmed action. The requester consumes the saved proposal before I/O. A timeout requires reconciliation in Linear.

The only accepted resource is the shared workspace. The plugin resolves an explicit project before searching or creating, checks the returned project after a mutation and requires an explicit null for unassigned issues. A team-only creation requires a team key. A watch compares its saved issue ID and project with the new observation before reporting a state or linked pull request.

## Host inventory

| Area | Responsibility after this change |
| --- | --- |
| Rig and prompts | The ten names, inputs and guidance come from `tools.ts`. The catalog resolves the standalone lookup and saved action operations through the access manifest. The existing skill declarations separate discovery, drafting and following. |
| Worker and policy | The worker checks audience, scope, connection and capabilities before every GraphQL attempt. The catalog validates preview and result schemas. A confirmed follow needs only read access. |
| Compatibility | The plugin declares text commands and decodes old proposal and watch actions. New records pin the SDK invocation revision. Confirmation repeats the preview and rejects a different destination or grant snapshot. |
| Setup | The shared loader opens existing encrypted reader and optional writer keys or OAuth tokens in place. The registered callback path and pending dashboard session format stay unchanged. Refresh uses the credential row lock and cannot widen consent. A narrower grant disables writes. Generated setup uses the same shared target and saved channel approvals. |

No migration or reconnection is required. Drain new proposals and watches before rolling back because older workers cannot interpret the new workflow records. Removing the plugin removes its commands, connection option, tools, skills and generated setup metadata.
