// Planner for the app_fixture connection used by broker tests. It emits an
// optional membership prerequisite before its own operation, like GitHub.
import { definePlugin } from "../../index";

type Params = Record<string, string>;
const call = (operation: string, params: Params = {}) => ({
  call: { operation, params, query: {}, body: null },
});

export default definePlugin({
  id: "app_fixture",
  operations: ["setup", "members", "repo", "extra", "plain"],
  run({ operation, args, results, connection }) {
    const owner = String(connection?.resource?.owner ?? args.owner ?? "");
    if (operation === "setup")
      return results.length ? { done: { data: { id: "42" }, link: "" } } : call("setup");
    if (operation === "members")
      return results.length
        ? { done: { data: { ok: true }, link: "" } }
        : call("members", { owner });
    if (operation === "repo") {
      if (!results.length) return call("members", { owner });
      if (results.length === 1) return call("repo", { owner, repo: String(args.repo) });
      return { done: { data: { name: String(args.repo) }, link: "" } };
    }
    if (operation === "extra" || operation === "plain") {
      if (!results.length) return call(operation, { owner });
      return { done: { data: { ok: true }, link: "" } };
    }
    throw new Error("Unknown operation");
  },
});
