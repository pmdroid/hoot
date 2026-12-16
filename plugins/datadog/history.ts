import { coverage, iso, type Window } from "../window";

type Scope = { service?: string; environment?: string; monitor_id?: string };

export function eventSearch(scope: Scope, window: Window) {
  const { service, environment, monitor_id } = scope;
  const terms = [];
  if (monitor_id) terms.push("@monitor.id:" + monitor_id);
  if (service) terms.push("service:" + service);
  if (environment) terms.push("env:" + environment);
  return {
    filter: {
      from: String(window.start),
      to: String(window.end - 1),
      query: terms.join(" ") || "*",
    },
    sort: "-timestamp",
    page: { limit: 10 },
  };
}

function monitorId(raw: unknown) {
  const id = typeof raw === "string" || Number.isSafeInteger(raw) ? String(raw) : "";
  return /^[1-9][0-9]{0,19}$/.test(id) ? id : null;
}

function evidence(
  window: Window,
  times: number[],
  response: any,
  partial: boolean,
  indexed = false,
) {
  const warnings = response.meta?.warnings;
  const limited =
    Array.isArray(warnings) &&
    warnings.some((w) => typeof w?.code === "string" && /retention/i.test(w.code));
  return {
    ...coverage(
      window,
      times,
      partial || !!response.meta?.page?.after || !!response.links?.next || !!warnings?.length,
    ),
    retention: limited ? "limited" : "unknown",
    sampling: indexed ? "possible" : "unknown",
  };
}

export function logCountCoverage(window: Window, times: number[], response: any, partial: boolean) {
  return evidence(window, times, response, partial, true);
}

export function historicalEvents(scope: Scope, window: Window, response: any) {
  if (
    !Array.isArray(response?.data) ||
    response.error != null ||
    response.errors != null ||
    response.meta?.status === "timeout"
  )
    throw new Error("Datadog events unavailable");
  const times: number[] = [];
  const rows = [];
  let partial = response.data.length >= 10;
  for (const row of response.data.slice(0, 10)) {
    const a = row?.attributes;
    const details = a?.attributes;
    const monitor = monitorId(details?.monitor_id ?? details?.monitor?.id);
    if (
      (scope.service && a?.service !== scope.service) ||
      (scope.environment &&
        (!Array.isArray(a?.tags) || !a.tags.includes("env:" + scope.environment))) ||
      (scope.monitor_id && monitor !== scope.monitor_id)
    )
      throw new Error("Datadog event outside scope");
    const time = Date.parse(a?.timestamp);
    if (
      !Number.isFinite(time) ||
      time < window.start ||
      time >= window.end ||
      typeof row?.id !== "string" ||
      !/^[a-zA-Z0-9_=-]{1,256}$/.test(row.id)
    ) {
      partial = true;
      continue;
    }
    times.push(time);
    rows.push({
      id: row.id,
      monitor_id: monitor,
      time: iso(time),
      status: typeof a.status === "string" && /^[a-z_]{1,32}$/.test(a.status) ? a.status : null,
    });
  }
  return {
    source: "datadog_search_events",
    service: scope.service ?? null,
    environment: scope.environment ?? null,
    coverage: evidence(window, times, response, partial),
    rows,
  };
}

// Apply after scope checks and before the existing metadata projection.
// Datadog may return the end bucket in two adjacent queries.
export function boundedTelemetry(operation: string, window: Window, response: any) {
  const times: number[] = [];
  let partial = false;
  function include(ms: number) {
    if (!Number.isFinite(ms) || ms < window.start || ms >= window.end) {
      if (ms !== window.end) partial = true;
      return false;
    }
    times.push(ms);
    return true;
  }
  if (operation === "metrics") {
    partial =
      response.series.length > 5 ||
      response.from_date > window.start ||
      response.to_date < window.end;
    const series = response.series.slice(0, 5).map((s: any) => {
      const pointlist = s.pointlist.filter((point: any) => {
        if (!Array.isArray(point) || !Number.isFinite(point[1])) {
          partial = true;
          return false;
        }
        return include(point[0]);
      });
      if (!pointlist.length) partial = true;
      return { ...s, pointlist };
    });
    return { data: { ...response, series }, coverage: evidence(window, times, response, partial) };
  }
  partial = response.data.length >= 10;
  const data = response.data.slice(0, 10).filter((row: any) => {
    const a = row?.attributes;
    return include(Date.parse(operation === "logs" ? a?.timestamp : a?.start_timestamp));
  });
  return {
    data: { ...response, data },
    coverage: evidence(window, times, response, partial, true),
  };
}
