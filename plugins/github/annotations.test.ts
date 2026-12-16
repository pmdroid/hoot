import { expect, test } from "bun:test";
import plugin from "./index";
import access from "./access";
import githubTools from "./tools";
import { redact } from "./redact";

const membership = {
  repositories: [{ owner: { login: "acme" }, name: "hoot", default_branch: "main" }],
};
const repo = "hoot";
const output = githubTools.tools.find((t) => t.name === "list_check_annotations")!.output!;
function annotations(args: Record<string, unknown>, rows: unknown[]) {
  const step = plugin.run({
    operation: "annotations",
    args: { repo, check_run_id: "151260277575", ...args },
    results: [membership, rows],
    connection: { resource: { owner: "acme" }, mode: "exchange" },
  });
  if (!("done" in step)) throw new Error("expected annotations result");
  expect(output.safeParse(step.done.data).success).toBe(true);
  return step.done.data as any;
}
const row = (over: Record<string, unknown> = {}) => ({
  path: "src/lib.rs",
  start_line: 10,
  end_line: 12,
  annotation_level: "failure",
  title: "Test failed",
  message: "Expected true",
  raw_details: "PLANTED_RAW_DETAIL",
  ...over,
});

test("redaction masks tokens, auth values, PEM blocks, URL queries and emails", () => {
  const leaks = [
    "ghp_abcdefghijklmnopqrstuvwxyz1234567890",
    "Bearer super-secret-token",
    "-----BEGIN PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecret\n-----END PRIVATE KEY-----",
    "https://example.com/signed/file?X-Amz-Signature=abcdef&token=secret",
    "octo@example.com",
  ];
  const result = redact(
    `token ${leaks[0]} uses ${leaks[1]} and\n${leaks[2]}\nthen ${leaks[3]} contact ${leaks[4]}`,
  );
  expect(result.redactions).toBe(5);
  for (const leak of leaks) {
    for (const piece of [
      leak,
      "ghp_",
      "Bearer",
      "PRIVATE KEY",
      "X-Amz-Signature",
      "octo@example.com",
    ])
      expect(result.text).not.toContain(piece);
  }
  expect(result.text).toContain("[redacted]");
  expect(redact("AWS key AKIAABCDEFGHIJKLMNOP").text).toBe("AWS key [redacted]");
  expect(redact("Authorization: Basic dXNlcjpwYXNz").text).toBe("Authorization: [redacted]");
  expect(redact("hash " + "a1b2c3d4".repeat(4)).text).toBe("hash [redacted]");
});

test("annotations remove control characters, clip after redaction and drop unsafe paths", () => {
  expect(redact("\u001b[31merror\u001b[0m\u0007text\n").text).toBe("errortext\n");
  const long = "word ".repeat(600);
  const data = annotations({}, [
    row({
      path: "deploy/.env.production",
      title: `t\u001b[31m${"word ".repeat(60)}`,
      message: `start ${"z".repeat(3000)}`,
      raw_details: "PLANTED_RAW_DETAIL",
    }),
    row({ message: long }),
  ]);
  expect(data.redactions).toBeGreaterThan(0);
  expect(data.annotations[0].path).toBeNull();
  expect(Array.from(data.annotations[1].message)).toHaveLength(500);
  expect(Array.from(data.annotations[0].title)).toHaveLength(200);
  expect(JSON.stringify(data)).not.toContain("\u001b");
  expect(JSON.stringify(data)).not.toContain("PLANTED_RAW_DETAIL");
});

test("annotations sort failures first, enforce row and page caps, and report empty results", () => {
  const twentyFive = Array.from({ length: 25 }, (_, i) =>
    row({
      title: `a-${i}`,
      annotation_level: i % 3 === 0 ? "notice" : i % 3 === 1 ? "warning" : "failure",
    }),
  );
  const capped = annotations({}, twentyFive);
  expect(capped.annotations).toHaveLength(20);
  expect(capped.partial).toBe(true);
  expect(capped.coverage).toMatchObject({ seen: 25, reason: "row_cap" });
  expect(capped.annotations[0].level).toBe("failure");

  const full = annotations(
    { page: 2 },
    Array.from({ length: 50 }, (_, i) => row({ title: `p-${i}` })),
  );
  expect(full.partial).toBe(true);
  expect(full.coverage).toMatchObject({ pages: 1, seen: 50, reason: "more_pages" });
  const call = plugin.run({
    operation: "annotations",
    args: { repo, check_run_id: "151260277575", page: 2 },
    results: [membership],
    connection: { resource: { owner: "acme" }, mode: "exchange" },
  });
  if (!("call" in call)) throw new Error("expected annotations call");
  expect(call.call).toMatchObject({
    params: { owner: "acme", repo, check_run_id: "151260277575" },
    query: { per_page: 50, page: 2 },
  });

  const empty = annotations({}, []);
  expect(empty.partial).toBe(false);
  expect(empty.redactions).toBe(0);
  expect(empty.annotations).toEqual([]);
  expect(empty.coverage).toMatchObject({ seen: 0, reason: null });

  for (const bad of ["abc", "0", "https://github.com/acme/hoot/actions/runs/1/job/2"])
    expect(() => annotations({ check_run_id: bad }, [])).toThrow();
});

test("GitHub access has no log route and only the API and hosted MCP origins", () => {
  expect(access.origins).toEqual(["https://api.github.com", "https://api.githubcopilot.com"]);
  for (const operation of Object.values(access.operations!)) {
    expect(operation.route.toLowerCase()).not.toContain("/logs");
  }
});
