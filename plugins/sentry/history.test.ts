import { expect, test } from "bun:test";
import plugin from "./index";
import tools from "./tools";

const now = Date.parse("2026-03-15T10:00:00Z");
const resource = { org: "shops", project: "checkout", project_id: "21", environment: "prod" };
const range = { start: "2026-03-10T15:30:00+05:30", end: "2026-03-10T10:15:00Z" };
const event = {
  id: "a".repeat(32),
  "issue.id": "42",
  timestamp: "2026-03-10T10:02:00Z",
  release: "checkout-7",
};
const search = (args = {}) => ({
  operation: "events",
  args: { query: "", ...range, ...args },
  now,
  resource,
  results: [],
});
function evidence(input: Parameters<typeof plugin.run>[0]) {
  const result = plugin.run(input);
  if (!("done" in result)) throw new Error("expected evidence");
  return tools.tools.find((t) => t.operation === input.operation)!.output!.parse(result.done.data);
}

test("historical events use the fixed deployment and exclude the unrelated live event", () => {
  expect(plugin.run(search())).toMatchObject({
    call: {
      query: { project: "21", environment: "prod", start: "2026-03-10T10:00:00Z", end: range.end },
    },
  });
  const data = evidence({
    ...search(),
    results: [{ data: [event, { ...event, timestamp: new Date(now).toISOString() }] }],
  });
  expect(data).toMatchObject({
    source: "sentry_search_events_range",
    project: "shops/checkout",
    environment: "prod",
    coverage: {
      status: "partial",
      first_observed: event.timestamp,
      last_observed: event.timestamp,
    },
  });
  expect(data.events).toHaveLength(1);
  expect(data.events[0]).toMatchObject({
    release: event.release,
    event_id: event.id,
    issue_id: "42",
  });
  expect(evidence({ ...search(), results: [{ data: [] }] }).coverage.status).toBe("empty_result");
});

test("restricted history, missing access and mixed windows cannot fall back to current data", () => {
  for (const args of [{ environment: "other" }, { project: "shops/other" }, { minutes: 10 }])
    expect(() => plugin.run(search(args))).toThrow();
  expect(() => plugin.run({ ...search(), resource: {} })).toThrow();
  expect(() => plugin.run({ ...search(), results: [{ errors: [] }] })).toThrow();
});

test("historical release creation follows a provider cursor within the same project", () => {
  const input = {
    operation: "releases",
    resource,
    args: range,
    now,
    results: [[{ dateCreated: new Date(now).toISOString(), version: "newer" }]],
    links: ['<https://other.invalid/>; rel="next"; results="true"; cursor="2:0:0"'],
  };
  expect(plugin.run(input)).toMatchObject({
    call: {
      operation: "releases",
      params: { org: "shops", project: "checkout" },
      query: { cursor: "2:0:0" },
    },
  });
  const row = { dateCreated: event.timestamp, version: event.release };
  expect(evidence({ ...input, results: [...input.results, [row]] })).toMatchObject({
    project_releases: [{ version: event.release, created: event.timestamp }],
    coverage: { status: "observed" },
  });
  expect(
    evidence({ ...input, results: Array(4).fill([]), links: Array(4).fill(input.links[0]) })
      .coverage.status,
  ).toBe("partial");
});

test("live Sentry events keep their own relative window and scope", () => {
  const input = {
    operation: "events",
    args: { minutes: 15, query: "" },
    resource,
    now,
    results: [],
  };
  expect(plugin.run(input)).toMatchObject({
    call: { query: { start: "2026-03-15T09:45:00Z", end: "2026-03-15T10:00:00Z" } },
  });
  const live = { ...event, id: "b".repeat(32), timestamp: "2026-03-15T09:58:00Z" };
  const data = evidence({ ...input, results: [{ data: [event, live] }] });
  expect(data.events).toHaveLength(1);
  expect(data.events[0].event_id).toBe(live.id);
  expect(data.coverage.mode).toBe("relative");
});
