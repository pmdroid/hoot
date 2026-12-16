# Correlate Datadog signals

For “Which checkout monitors exist?” use `datadog_list_monitors` with plain name words such as `checkout`. It returns up to ten matches in any state. For “What's firing?” use `datadog_list_alerting_monitors` without arguments. For one monitor's type, thresholds, state and alerting groups use `datadog_get_monitor` with its numeric ID; group names stay private and only safe service/env tags are shown. Neither list reconstructs past transitions.

Resolve the original event time, offset, service and environment. Slack posting time can lag. Ask if unclear. For historical alerts use `datadog_search_events` with the original monitor_id when known. Carry the same start and end into `datadog_query_metrics_range`, `datadog_search_logs_range` and `datadog_search_traces_range`. Compare equal intervals before, during and after onset. Use whole seconds with Z or an offset, up to 24 hours apart. Omit minutes. For current incidents use 1–1440 minutes ending now. If history is unavailable, state the access or retention gap. Never substitute today’s traffic.

1. Carry the same service and environment values in separate fields across reads, for example checkout and prod. Keep filters out of the plain query. If a tag is uncertain, ask which deployment was affected.
2. Use `datadog_query_metrics` with a known metric name and avg, sum, min or max. Aggregation combines matching series. Compare like units, traffic and scope against a known healthy interval. A longer look-back overlaps the incident. Label it as context if no independent baseline exists.
3. Match `datadog_search_logs` metadata to metric changes by time, status and error kind. Follow a hexadecimal trace ID of at least 16 characters with `datadog_search_traces`. Log search would treat it as text. Check span timing and service before linking symptoms.

Report which observations agree and where evidence ends. Ten logs or spans and up to five metric summaries are bounded samples. Sampling, indexing, retention and missing tags can all leave gaps. Check tag spelling and window coverage before inferring recovery.
