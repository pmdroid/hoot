import { expect, test } from "bun:test";
import { coverage, resolveWindow } from "./window";

const now = Date.parse("2026-03-15T10:00:00Z");
const incident = { start: "2026-03-10T15:30:00+05:30", end: "2026-03-10T10:15:00Z" };

test("a delayed page and a separate live alert never shift the original event", () => {
  const post = Date.parse("2026-03-10T11:35:00Z");
  const historical = resolveWindow(incident, now);
  expect(historical).toEqual(resolveWindow(incident, post));
  expect(historical.start).toBe(now - 5 * 86400000);
  expect(resolveWindow({ minutes: 15 }, now)).toEqual({
    start: now - 900000,
    end: now,
    mode: "relative",
  });
  expect(
    coverage(historical, [historical.end, historical.start + 1000, historical.start]),
  ).toMatchObject({
    first_observed: "2026-03-10T10:00:00Z",
    last_observed: "2026-03-10T10:00:01Z",
    status: "partial",
  });
  expect(coverage(historical, []).status).toBe("empty_result");
});

test("incomplete, mixed, ambiguous, normalized, reversed, future and oversized ranges fail closed", () => {
  for (const args of [
    {},
    { start: incident.start },
    { ...incident, minutes: 1 },
    { ...incident, start: incident.end },
    ...[
      "2026-03-10T10:00:00",
      "2026-02-29T10:00:00Z",
      "2026-03-10T10:00:00-00:00",
      "2026-03-10T10:00:00+14:30",
      "2026-03-10T10:16:00Z",
      "2026-03-09T10:14:59Z",
    ].map((start) => ({ ...incident, start })),
    { start: "2026-03-15T09:00:00Z", end: "2026-03-15T10:00:01Z" },
  ])
    expect(() => resolveWindow(args, now)).toThrow("Invalid investigation window");
});
