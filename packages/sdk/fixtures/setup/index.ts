// Sample cloud agent planner for setup fixtures. It is never bundled or
// registered as a provider. Each option source and the connection test are
// single REST reads whose results follow the option contract
// `{ items: [...], cursor?: string }`.
import { defineRestPlugin } from "../../index";

type Row = Record<string, unknown>;
const str = (value: unknown) => (typeof value === "string" ? value.slice(0, 200) : "");
const page = (data: any, map: (row: Row) => Row) => ({
  items: Array.isArray(data?.items) ? data.items.slice(0, 100).map(map) : [],
  ...(typeof data?.cursor === "string" ? { cursor: data.cursor.slice(0, 512) } : {}),
});

export default defineRestPlugin("sample_agent", {
  account: { project: (data) => ({ login: str(data?.login) }) },
  organizations: {
    plan: (args) => ({ limit: Number(args.limit) || 50 }),
    project: (data) => page(data, (o) => ({ id: str(o.id), name: str(o.name) })),
  },
  repositories: {
    plan: (args) => ({
      organization: String(args.organization ?? ""),
      limit: Number(args.limit) || 50,
      ...(typeof args.query === "string" ? { query: args.query } : {}),
      ...(typeof args.cursor === "string" ? { cursor: args.cursor } : {}),
    }),
    project: (data) =>
      page(data, (r) => ({ full_name: str(r.full_name), description: str(r.description) })),
  },
  launch: { project: (data) => ({ id: str(data?.id), status: str(data?.status) }) },
});
