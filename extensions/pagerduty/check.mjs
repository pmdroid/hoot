import assert from "node:assert/strict";
import plugin from "./index.ts";
import access from "./access.ts";
import cases from "./responses.json";

const run = (operation, args = {}, ...results) => plugin.run({ operation, args, results });
const [list, detail, rotation] = cases;
assert.deepEqual(run("incidents", list.args).call.query, {
  ...list.args,
  limit: 10,
  offset: 0,
  sort_by: "created_at:desc",
});
assert.deepEqual(run("incident", detail.args).call.params, detail.args);
assert.deepEqual(run("oncalls", rotation.args).call.query, {
  since: rotation.args.at,
  until: rotation.args.at,
  limit: 10,
  offset: 10,
});
assert.deepEqual(run("oncalls").call.query, { limit: 10, offset: 0 });
for (const op of Object.values(access.operations)) {
  assert.equal(op.access, "read");
  assert.equal(op.method, "GET");
  assert.equal(op.origin, "https://api.pagerduty.com");
}
assert.throws(() => run("incident", { incident_id: "POTHER1" }, detail.response));
assert.throws(() => run("incident", { incident_id: "123/notes" }));
assert.throws(() => run("oncalls", {}, rotation.response));
assert.throws(() => run("incidents", {}, { incidents: [], offset: 0, more: true }));
assert.throws(() => run("incidents", {}, { offset: 0, more: false }));
const last = run("incidents", { offset: 9990 }, { ...list.response, offset: 9990 }).done.data;
assert.equal(last.more, true);
assert.equal(last.next_offset, null);
