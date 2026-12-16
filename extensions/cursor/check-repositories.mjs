import assert from "node:assert/strict";
import plugin from "./index.ts";

const items = Array.from({ length: 100 }, (_, i) => ({ url: "https://github.com/example/r" + i }));
const target = "https://github.com/Example/CLI";
items.push({ url: target });

function list(args, extra = {}) {
  return plugin.run({ operation: "repositories", args, results: [{ items, ...extra }] }).done.data;
}

assert.equal(list({}).repositories.length, 100);
assert.equal(list({}).more, true);
assert.deepEqual(list({ repository: "example/cli" }), { repositories: [target], more: false });
assert.deepEqual(list({ repository: "example/cl" }, { partial: true }), {
  repositories: [],
  more: true,
});
