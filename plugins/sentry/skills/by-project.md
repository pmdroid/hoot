# Find recent issues across authorized projects

For “What broke in production on API?” search `sentry_list_projects` for api. Follow next_cursor as after beyond 25 results. Choose the returned org/project, then use `sentry_list_environments` for its exact case-sensitive deployment name. Ask which match to use if ambiguous.

Call `sentry_list_project_issues` with that project, environment and 1–60 minutes ending now, for example 30. Report each scope checked and any unchecked pages. Up to five recent groups can hide older failures. Preserve the numeric issue ID and ask for a specific group if the sample misses the symptom.

For a past alert, match the original service and environment to the discovered pair. Resolve event time and timezone separately from Slack delivery. Ask if ambiguous. Skip recent issue lists. Use `sentry_search_events_range` with the pair, query and explicit start and end. Compare event IDs, timestamps and versions with `sentry_list_releases_range` for the same project and bounds, omitting environment. State partial coverage or missing access and never substitute live data.
