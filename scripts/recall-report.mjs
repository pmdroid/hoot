// Compare reports from the opt-in Hoot pilot. No credentials or requests.
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
const modes = ["recall_memory", "recall_sessions", "recall_both"];
const ratio = (n, d) => (d ? Number((n / d).toFixed(4)) : null);
const sum = (rows, key) =>
  rows.length && rows.every((row) => Number.isFinite(row[key]))
    ? rows.reduce((n, row) => n + row[key], 0)
    : null;
const percentile = (rows, p) =>
  rows.length
    ? rows.map((r) => r.elapsed_ms).sort((a, b) => a - b)[Math.ceil(rows.length * p) - 1]
    : null;

export function compare(reports) {
  assert(
    reports.length && reports.length % 3 === 0,
    "Supply complete triples in memory, sessions, both order.",
  );
  const models = new Set(reports.map((r) => r.model));
  assert(models.size === 1 && reports[0].model, "Use one model for all trials.");
  const names = reports[0].steps.map((s) => s.name);
  assert(names.length && new Set(names).size === names.length, "Missing or duplicate scenario.");
  for (const [i, r] of reports.entries()) {
    assert.equal(r.suite, modes[i % 3], "Mismatched report order");
    assert(
      ["passed", "behavior_failed"].includes(r.outcome) && r.provider_failures.length === 0,
      "Exclude failed provider trials.",
    );
    assert.deepEqual(
      r.steps.map((s) => s.name),
      names,
      "Incomplete or mismatched trial.",
    );
    assert.deepEqual(
      r.steps.map((s) => s.historical),
      reports[0].steps.map((s) => s.historical),
      "Scenario categories differ.",
    );
    for (const s of r.steps)
      assert(
        typeof s.passed === "boolean" &&
          typeof s.historical === "boolean" &&
          Number.isFinite(s.elapsed_ms),
        "Incomplete score.",
      );
  }
  const trials = reports.length / 3;
  const groups = modes.map((mode) => reports.filter((r) => r.suite === mode));
  const scenarios = groups.map((g) => g.flatMap((r) => r.steps));
  const rows = scenarios.map((steps, i) => {
    const history = steps.filter((s) => s.historical);
    const supported = history.filter((s) => s.passed).length;
    const traces = groups[i].flatMap((r) => r.trace);
    const cost = sum(traces, "cost");
    const pairs = steps.map((s, j) => ({ s, base: scenarios[0][j] }));
    const regressions = pairs.filter(({ s, base }) => base.passed && !s.passed);
    const trialAccuracy = groups[i].map((report) => {
      const historical = report.steps.filter((s) => s.historical);
      return ratio(historical.filter((s) => s.passed).length, historical.length);
    });
    return {
      trialAccuracy,
      mode: modes[i],
      history: history.length,
      supported,
      accuracy: ratio(supported, history.length),
      evidenceFound: ratio(history.filter((s) => s.found).length, history.length),
      correctButMissingSource: history.filter((s) => s.correct && !s.cited).length,
      wrongDespiteEvidence: history.filter((s) => s.found && !s.correct).length,
      correctAmongExpectedCitations: ratio(
        history.filter((s) => s.correct && s.cited).length,
        history.filter((s) => s.cited).length,
      ),
      toolUse: Object.fromEntries(
        ["memory_search", "session_search", "session_read"].map((tool) => [
          tool,
          steps.filter((s) => s[tool]).length,
        ]),
      ),
      missedLookups: history.filter((s) => !s.session_search && !s.memory_search).length,
      unnecessaryReads: steps.filter(
        (s) => ["preference", "correction"].includes(s.name) && s.session_read,
      ).length,
      wins: pairs.filter(({ s, base }) => s.passed && !base.passed).length,
      ties: pairs.filter(({ s, base }) => s.passed === base.passed).length,
      losses: regressions.length,
      regressions: regressions.map((r) => r.s.name),
      medianMs: percentile(steps, 0.5),
      p95Ms: percentile(steps, 0.95),
      inputTokens: sum(traces, "input_tokens"),
      costPerQuestion: cost === null ? null : ratio(cost, steps.length),
      costPerSupportedAnswer:
        cost === null ? null : ratio(cost, steps.filter((s) => s.passed).length),
      byScenario: Object.fromEntries(
        names.map((n) => [n, ratio(steps.filter((s) => s.name === n && s.passed).length, trials)]),
      ),
    };
  });
  return {
    model: reports[0].model,
    trials,
    rows,
    pairedGainByTrial: rows[2].trialAccuracy.map((v, i) =>
      v === null || rows[0].trialAccuracy[i] === null
        ? null
        : Number(((v - rows[0].trialAccuracy[i]) * 100).toFixed(2)),
    ),
    combinedGainPoints:
      rows[2].accuracy === null || rows[0].accuracy === null
        ? null
        : Number(((rows[2].accuracy - rows[0].accuracy) * 100).toFixed(2)),
  };
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  console.log(
    JSON.stringify(
      compare(process.argv.slice(2).map((path) => JSON.parse(readFileSync(path, "utf8")))),
      null,
      2,
    ),
  );
}
