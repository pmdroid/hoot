# Investigate a firing monitor

For “Did checkout recover after the page?” record the alert time, timezone, affected group and any recovery message. Run `datadog_list_alerting_monitors` with no arguments on the connected site. Match the monitor by returned identity. Absence now cannot establish when it recovered or whether it fired earlier.

Use `datadog_search_logs` around the page. For a timeout 12 minutes ago, try query `timeout`, minutes 20, service `checkout` and environment `prod` if those tags are confirmed. Compare error kinds and HTTP statuses just before and after the page. Only metadata for up to ten events is available. Keep a matching trace ID for follow-up.

If nothing matches, try an empty query with the same tags. The look-back ends now and stops at 1440 minutes. For older alerts request the original time-stamped evidence. Separate current state, observed impact and suspected cause. Sparse logs alone cannot clear the alert.
