# Investigate a Sentry error group

Match the service and deployment before comparing events. For fixed access omit project and environment. With all-project access use `sentry_list_projects` and `sentry_list_environments` to resolve an exact pair such as acme/api and production. Pass both on scoped reads. Ask which deployment if several fit.

For “Did the checkout timeout start with this release?”:

1. Read `sentry_get_issue` with the decimal group ID as a string. Record status, level, first seen, last seen and total occurrences. Discovery time in a notification can be much later. The total is not a count for the incident window.
2. Use `sentry_search_events` with plain words such as `timeout` or an empty query and 1–1440 minutes ending now. For past events use `sentry_search_events_range` with start and end up to 24 hours apart. Check the returned issue_id before using an event's timestamp, error type or release. Generic titles can group unrelated leads. If none of the ten results matches, refine the window or request a matching event.
3. Copy issue_id and the 32-hex event_id from one row into `sentry_get_stack_trace`. Pick the in-app frame nearest the failure and a useful caller. Give file, line and function, and explain what operation they identify. Up to 12 sanitized frames omit variables and source. If empty, try another event in that group.
4. Compare the event version to `sentry_list_releases` over 1–43200 minutes or `sentry_list_releases_range` with an absolute interval up to 30 days. Supply project only for all-project access and always omit environment. Release creation is project-wide. A matching version supports a timeline, but proving rollout requires deployment evidence.

For historical questions, take event time and timezone from the original alert. Slack ts is posting time. Ask for missing context. Supply whole seconds with Z or a numeric offset, for example start 2026-03-10T10:00:00Z and end 2026-03-10T10:15:00Z, excluding end. Omit minutes. Cite the UTC bounds and first and last observed evidence. Report incomplete scans, sampling, retention and authorization gaps separately from an empty result. Never use live issues to fill gaps.
