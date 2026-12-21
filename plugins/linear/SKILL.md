# Find Linear work

Start with the question's scope. Teams own issues. Projects can span teams and are optional.

- For “What's open in Engineering without a project?” resolve Engineering with `linear_list_teams`. Pass the returned key such as ENG to `linear_list_open_issues`. Omit team for all visible teams. Inspect the project field for null locally across pages of ten. There is no project filter on this call. An empty project list says nothing about the backlog.
- For a project name use `linear_list_projects`, then `linear_get_project` with its exact name or ID. Ask which match the requester meant if several fit. For paged results pass next_cursor unchanged as after. Say which pages remain if stopping early.
- For ENG-42 use `linear_get_issue` directly. For possible duplicates use `linear_search_issue_titles` with a distinctive substring such as `checkout timeout` (up to 100 UTF-8 bytes). It matches titles across states, with an optional project. Descriptions, assignees and team filters are unsupported. Try a shorter variant and inspect the closest keys and statuses before recommending new work.

For issue creation, omit an unknown team. Hoot uses the sole visible team, or asks which one. Use the exact key or project ID picked by the requester. A choice supplies the destination, not approval to write.

Report existing matches and limits. Ten title results can miss a duplicate. An empty result alone gives no authority to create anything. Only the requester can confirm a proposed change in this thread.

- Linear App connections use the read-only hosted MCP endpoint for issue lookup, project and team listing, and project detail; open-issue listing, title search, target resolution and confirmed writes remain on GraphQL. Report partial pages from `next_cursor` and never infer open work from an empty project list.
