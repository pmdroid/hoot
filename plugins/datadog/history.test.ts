import { expect, test } from "bun:test";
import { resolveWindow } from "../window";
import { boundedTelemetry, eventSearch, historicalEvents } from "./history";

const now = Date.parse("2026-03-15T10:00:00Z");
const range = resolveWindow(
  { start: "2026-03-10T05:00:00-05:00", end: "2026-03-10T10:15:00Z" },
  now,
);
const scope = { monitor_id: "81", service: "checkout", environment: "prod" };
const event = {
  id: "event-1",
  attributes: {
    timestamp: "2026-03-10T10:03:00Z",
    attributes: { monitor_id: 81 },
    status: "error",
    service: "checkout",
    tags: ["env:prod"],
    message: "discard",
  },
};

test("a monitor's five-day-old evidence uses its event clock and flags retention warnings", () => {
  expect(eventSearch(scope, range).filter).toEqual({
    from: String(now - 5 * 86400000),
    to: String(range.end - 1),
    query: "@monitor.id:81 service:checkout env:prod",
  });
  const result = historicalEvents(scope, range, {
    data: [event],
    meta: { warnings: [{ code: "retention_limit", detail: "discard" }] },
  });
  expect(result.rows).toEqual([
    { id: "event-1", monitor_id: "81", status: "error", time: event.attributes.timestamp },
  ]);
  expect(result.coverage).toMatchObject({ status: "partial", retention: "limited" });
  expect(JSON.stringify(result)).not.toContain("discard");
});
test("no historical events is distinct from missing scope, provider failure and live results", () => {
  expect(historicalEvents(scope, range, { data: [] }).coverage.status).toBe("empty_result");
  for (const response of [
    { errors: ["discard"] },
    { data: [{ ...event, attributes: { ...event.attributes, service: "billing" } }] },
  ])
    expect(() => historicalEvents(scope, range, response)).toThrow();
  const result = historicalEvents(scope, range, {
    data: [
      { ...event, attributes: { ...event.attributes, timestamp: new Date(now).toISOString() } },
    ],
  });
  expect(result.coverage.status).toBe("partial");
  expect(result.rows).toEqual([]);
});

test("adjacent comparisons count boundary points once and preserve missing samples", () => {
  const width = range.end - range.start;
  const times = [range.start - width, range.start, range.end, range.end + width];
  const values = [10, 70, 12, 8];
  for (const i of [0, 1, 2]) {
    const window = { ...range, start: times[i], end: times[i + 1] };
    const result = boundedTelemetry("metrics", window, {
      series: [
        {
          pointlist: [
            [times[i], values[i]],
            [times[i] + 1, null],
            [times[i + 1], values[i + 1]],
          ],
        },
      ],
    });
    expect(result.data.series[0].pointlist).toEqual([[times[i], values[i]]]);
    expect(result.coverage.status).toBe("partial");
  }
});

test("indexed logs and spans exclude an unrelated current alert", () => {
  for (const operation of ["logs", "traces"]) {
    const data = [range.start, now].map((ms) => ({
      attributes: {
        [operation === "logs" ? "timestamp" : "start_timestamp"]: new Date(ms).toISOString(),
      },
    }));
    const result = boundedTelemetry(operation, range, { data });
    expect(result.data.data).toEqual([data[0]]);
    expect(result.coverage.status).toBe("partial");
  }
});
