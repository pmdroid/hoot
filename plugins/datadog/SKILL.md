# Correlate Datadog signals

For “Which checkout monitors exist?” use `datadog_list_monitors` with plain name words such as `checkout`. It returns up to ten matches in any state. For “What's firing?” use `datadog_list_alerting_monitors` without arguments. Neither result reconstructs past transitions.

Anchor the investigation to the reported time and timezone. Choose the shortest look-back covering onset plus a quiet lead-in. Windows end now and accept 1–1440 whole minutes. For an event 20 minutes ago, try 30 minutes and compare timestamps before and after onset. If it falls outside coverage, ask for a dated snapshot. Never substitute today's traffic.

1. Carry the same service and environment values in separate fields across reads, for example checkout and prod. Keep filters out of the plain query. If a tag is uncertain, ask which deployment was affected.
2. Use `datadog_query_metrics` with a known metric name and avg, sum, min or max. Aggregation combines matching series. Compare like units, traffic and scope against a known healthy interval. A longer look-back overlaps the incident. Label it as context if no independent baseline exists.
3. Match `datadog_search_logs` metadata to metric changes by time, status and error kind. Follow a hexadecimal trace ID of at least 16 characters with `datadog_search_traces`. Log search would treat it as text. Check span timing and service before linking symptoms.

Report which observations agree and where evidence ends. Ten logs or spans and up to five metric summaries are bounded samples. Sampling, indexing, retention and missing tags can all leave gaps. Check tag spelling and window coverage before inferring recovery.
