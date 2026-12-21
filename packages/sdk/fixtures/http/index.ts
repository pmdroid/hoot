// Planner for the http_fixture access declaration. Bundled into the test
// build only and never registered as a provider.
import { defineHttpPlugin, mcp } from "../../index";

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
    next: (pages, args) =>
      pages.at(-1)?.next
        ? {
            params: { project: text(args.project) },
            query: { limit: 5, state: text(pages.at(-1).next) },
          }
        : null,
    project: (_, _args, pages) => ({ items: pages.flatMap((page) => items(page).items) }),
  },
  detail: {
    plan: (args) => ({ params: { project: text(args.project) }, query: { id: text(args.id) } }),
    next: (pages, args) =>
      pages.at(-1)?.next
        ? { params: { project: text(args.project) }, query: { id: text(pages.at(-1).next) } }
        : null,
    project: (_, _args, pages) => ({ title: text(pages.at(-1)?.title) }),
  },
  chooseTeam: {
    plan: (args) => ({ params: { project: text(args.project) } }),
    project: (data) => {
      if (!Array.isArray(data?.choices)) throw new Error("Invalid team choices");
      return {
        clarification: text(data.clarification),
        choices: data.choices.map((row: any) => ({
          label: text(row.label),
          value: text(row.value),
        })),
      };
    },
  },
  log: {
    plan: (args) => ({ params: { project: text(args.project) } }),
    project: (data) => {
      if (
        typeof data?.text !== "string" ||
        data.text.length > 65536 ||
        typeof data.truncated !== "boolean" ||
        !Number.isSafeInteger(data.bytes) ||
        data.bytes < 0
      )
        throw new Error("Invalid log response");
      return { text: data.text, truncated: data.truncated, bytes: data.bytes };
    },
  },
  search: { plan: (args) => ({ body: { query: text(args.query) } }), project: items },
  mcpSearch: {
    plan: (args) => mcp.callTool("lookup", { query: text(args.query) }),
    project: (data) => items(mcp.result(data)),
  },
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
