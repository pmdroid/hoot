# Investigate a monitor alert

Read the original alert as evidence. Resolve its event time, timezone or numeric offset, service, environment, monitor ID and affected group. Slack ts is the posting time and may be delayed. Ask for missing time or ambiguous deployment details. Keep other live alerts separate.

Call `datadog_get_monitor` with the monitor ID first to read its type, thresholds, current state and alerting groups. Use the earliest group `last_triggered` time as the start of the time range for logs, metrics and spans; do not guess a window. For an active incident use `datadog_list_alerting_monitors` with no arguments. Absence now cannot show when a monitor recovered. For historical evidence use `datadog_search_events` with start and end, the original monitor_id if known and matching service and environment tags. Use whole seconds with Z or an explicit offset. Record event IDs, status and UTC timestamps. Never infer a transition from current state.

Use `datadog_search_logs_range` with the same bounds and tags. For a live timeout 12 minutes ago, try `datadog_search_logs` with query `timeout`, minutes 20 and the original tags instead. If nothing matches, try an empty query without changing the scope. Compare status and error kinds and carry trace IDs forward.

Use `datadog_query_metrics_range` for equal, non-overlapping intervals before, during and after the alert. Hold metric, aggregation, service and environment constant. Report the first and last observations, sample counts and gaps. Separate restricted access, expired history and partial samples from a successful empty search. Request dated evidence when history is unavailable. Never substitute a live lookup.
