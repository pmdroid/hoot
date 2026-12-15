# Check recent issues in a fixed deployment

For “Any errors in the last half hour?” call `sentry_list_issues` with minutes 30 alone. The channel already fixes project and environment. Use 1–60 minutes ending now. Flag a request for a different deployment as outside this scope.

Report up to five groups by most recent activity. Keep the numeric group ID for detail work because categories can repeat. An empty sample cannot establish service health. Ask for the affected time or a group ID if the reported failure is missing.

For a past alert, extract event time, offset, service and environment from the original alert. Ask if ambiguous. Slack ts may be delayed. Skip recent issue lists. Use `sentry_search_events_range` with query and explicit start and end, then `sentry_list_releases_range` with those bounds. Omit project and environment on both. Compare the returned event ID, timestamp and version with project-wide creation times. Report gaps in retention or access without falling back to live data.
