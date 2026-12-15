// Planner for the http_fixture access declaration. Bundled into the test
// build only and never registered as a provider.
import { defineHttpPlugin } from "../../index";

const text = (value: unknown) => {
  if (typeof value !== "string" || value.length > 200) throw new Error("Invalid item");
  return value;
};
const items = (data: any) => {
  if (!Array.isArray(data?.items)) throw new Error("Invalid items");
  return { items: data.items.map((item: any) => ({ id: text(item.id) })) };
};

export default defineHttpPlugin("http_fixture", {
  items: {
    plan: (args) => ({
      params: { project: text(args.project) },
      query: { limit: 5, state: "open" },
    }),
    project: items,
  },
  search: { plan: (args) => ({ body: { query: text(args.query) } }), project: items },
  graph: {
    plan: () => ({ body: { first: 5 } }),
    project: (data) => items(data?.data),
  },
  create: {
    plan: (args) => ({
      params: { project: text(args.project) },
      body: { title: text(args.title) },
    }),
    project: (data) => ({ id: text(data?.id) }),
  },
  // Tries to reach a route the access declaration does not list.
  escape: { plan: () => ({ params: { project: "../admin" } }), project: () => ({}) },
});
