# Locate a latency increase

For “Is checkout p95 worse?” establish the route, service, environment, time and units. With `datadog_query_metrics`, try metric `trace.http.request.duration`, aggregation `avg`, minutes 15 and separate service and environment tags if that metric is recorded there. Compare sample count, latest value and range against a healthy period with the same aggregation and similar load. Neither an average nor a maximum gives p95. Ask for a recorded percentile series if needed.

Windows run back 1–1440 minutes from now. A 60-minute summary includes the last 15 minutes, so it cannot isolate the previous 45. State when a baseline or the incident itself is unavailable.

Use `datadog_search_traces` with the same window and tags, plus a plain operation word, an empty query or a known trace ID of at least 16 hex characters. Compare start and end times for slow and ordinary spans on the same operation where available. Avoid adding overlapping spans. Report the slow segment and check whether the metric moved too. Up to ten indexed spans can miss slow requests through sampling or retention. Ask for a specific slow trace if evidence is thin.
