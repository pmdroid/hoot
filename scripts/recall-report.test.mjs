import { test } from "node:test";
import assert from "node:assert/strict";
import { compare } from "./recall-report.mjs";
const triple = ["recall_memory", "recall_sessions", "recall_both"].map((suite, i) => ({
  model: "fixture",
  suite,
  outcome: "passed",
  provider_failures: [],
  trace: [{ cost: 0, input_tokens: 5 }],
  steps: [
    { name: "incident", historical: true, found: i > 0, passed: i > 0, elapsed_ms: 121 },
    { name: "correction", historical: false, passed: i !== 1, elapsed_ms: 15 },
  ],
}));
test("compare identical scenarios and preserve regressions", () => {
  const report = compare([...triple, ...triple]);
  assert.equal(report.trials, 2);
  assert.equal(report.combinedGainPoints, 100);
  assert.deepEqual(report.pairedGainByTrial, [100, 100]);
  assert.equal(report.rows[2].wins, 2);
  assert.equal(report.rows[1].losses, 2);
  assert.equal(report.rows[0].accuracy, 0);
  assert.equal(report.rows[0].p95Ms, 121);
  assert.equal(report.rows[2].costPerSupportedAnswer, 0);
});
test("incomplete or failed trials cannot improve the score", () => {
  assert.throws(() => compare(triple.slice(1)));
  assert.throws(() =>
    compare([...triple.slice(0, 2), { ...triple[2], provider_failures: ["timeout"] }]),
  );
  assert.throws(() => compare([{ ...triple[0], model: "other" }, ...triple.slice(1)]));
});
