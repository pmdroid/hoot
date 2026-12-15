// Planner for the app_fixture connection used by broker tests. It emits an
// optional membership prerequisite before its own operation, like GitHub.
import { definePlugin } from "../../index";

type Params = Record<string, string>;
const call = (operation: string, params: Params = {}) => ({
  call: { operation, params, query: {}, body: null },
});
const graph = (variables: Record<string, unknown>) => ({
  call: { operation: "graph", params: {}, query: {}, body: variables },
});

export default definePlugin({
  id: "app_fixture",
  operations: ["setup", "members", "repo", "extra", "plain", "graph"],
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
    if (operation === "graph") {
      if (!results.length) {
        if (args.variables && typeof args.variables === "object" && !Array.isArray(args.variables))
          return graph(args.variables as Record<string, unknown>);
        return graph({
          owner,
          ...(args.term === undefined ? {} : { term: String(args.term) }),
        });
      }
      return { done: { data: results[results.length - 1], link: "" } };
    }
    throw new Error("Unknown operation");
  },
});
