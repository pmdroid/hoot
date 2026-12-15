import type { Call, Invocation, Step } from "../../packages/sdk";
import { decimalId, fullSha, project } from "./projection";

const segment = (s: unknown): s is string =>
  typeof s === "string" && /^[a-zA-Z0-9._-]{1,100}$/.test(s) && s !== "." && s !== "..";
const revision = (value: unknown) => typeof value === "string" && /^[0-9a-f]{7,40}$/.test(value);
function path(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length <= 400 &&
    encodeURIComponent(value).replace(/%../g, "x").length <= 400 &&
    value
      .split("/")
      .every(
        (p) =>
          p &&
          p !== "." &&
          p !== ".." &&
          !/[\\\p{Cc}]/u.test(p) &&
          !/^(?:\.git|\.npmrc|\.netrc|id_rsa|id_ed25519|credentials)$|^\.env|\.(?:key|pem)$/i.test(
            p,
          ),
      )
  );
}
function requireValue(ok: unknown): asserts ok {
  if (!ok) throw new Error("Invalid or unavailable resource");
}
const same = (a: unknown, b: string) =>
  typeof a === "string" && a.toLowerCase() === b.toLowerCase();

function installation(rows: any, owner: string) {
  requireValue(Array.isArray(rows));
  const id = rows.find((row) => same(row?.account?.login, owner) && row.suspended_at == null)?.id;
  return decimalId(id);
}

function excerpt(data: any, args: Invocation["args"]) {
  requireValue(
    data?.path === args.path &&
      data.type === "file" &&
      data.encoding === "base64" &&
      data.submodule_git_url == null &&
      typeof data.content === "string",
  );
  // QuickJS has no atob or TextDecoder. Decode UTF-8 in bounded chunks and
  // reject invalid sequences, including those outside the requested excerpt.
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  const raw = data.content.replace(/\n/g, "");
  requireValue(raw.length % 4 === 0 && !/[^a-zA-Z0-9+/=]/.test(raw) && !/=.*[^=]|===/.test(raw));
  let bits = 0,
    n = 0,
    encoded = "",
    text = "";
  for (let i = 0; i < raw.length; i++) {
    const c = alphabet.indexOf(raw[i]);
    if (c < 0) break;
    bits = (bits << 6) | c;
    n += 6;
    if (n >= 8) {
      n -= 8;
      const b = (bits >> n) & 255;
      requireValue(b !== 0);
      encoded += "%" + b.toString(16).padStart(2, "0");
      if (encoded.length >= 12288 && b < 128) {
        text += decodeURIComponent(encoded);
        encoded = "";
      }
    }
  }
  requireValue((bits & ((1 << n) - 1)) === 0);
  text += decodeURIComponent(encoded);
  requireValue(!text.includes("PRIVATE KEY-----"));
  const start = args.start_line ?? 1;
  const lines = [];
  let offset = 0;
  for (let line = 1; offset < text.length && lines.length < 121; line++) {
    const end = text.indexOf("\n", offset);
    if (line >= start)
      lines.push(
        text
          .slice(offset, end < 0 ? undefined : end)
          .replace(/\r$/, "")
          .slice(0, 1002),
      );
    if (end < 0) break;
    offset = end + 1;
  }
  return { sha: data.sha, lines };
}

function call(operation: string, params: Call["params"] = {}, query: Call["query"] = {}): Step {
  return { call: { operation, params, query, body: null } };
}

export function read({ operation: op, args, results, connection }: Invocation): Step {
  requireValue(connection);
  const {
    mode,
    resource: { owner },
  } = connection;
  requireValue(typeof owner === "string" && /^[a-z0-9](?:[a-z0-9-]{0,37}[a-z0-9])?$/i.test(owner));
  if (mode === "discovery") {
    requireValue(op === "setup_installations");
    return results.length
      ? { done: { data: { id: installation(results[0], owner) }, link: "" } }
      : call(op, {}, { per_page: 100 });
  }
  const listing = op === "repositories" || op === "setup_repositories";
  const { repo, number, git_ref: ref } = args;
  if (op === "commit") requireValue(revision(args.sha));
  if (op === "compare") requireValue(revision(args.base) && revision(args.head));
  if (!listing) requireValue(segment(repo));
  if (op === "contents") requireValue(path(args.path));
  if (ref !== undefined || op === "checks")
    requireValue(typeof ref === "string" && ref.length <= 200 && ref.split("/").every(segment));
  const checksPage = args.page === undefined ? 1 : args.page;
  const checksFilter = args.filter === undefined ? "latest" : args.filter;
  if (op === "checks") {
    requireValue(Number.isInteger(checksPage) && checksPage >= 1 && checksPage <= 10);
    requireValue(checksFilter === "latest" || checksFilter === "all");
    if (checksPage > 1) requireValue(fullSha(ref));
  }
  if (op === "search")
    requireValue(
      typeof args.query === "string" &&
        /^[A-Za-z0-9 ._-]{1,100}$/.test(args.query) &&
        args.query.trim(),
    );
  const oauth = mode === "oauth";
  if (oauth && !results.length) return call("installations", {}, { per_page: 100 });
  const id = oauth ? installation(results[0]?.installations, owner) : null;
  let i = oauth ? 1 : 0;
  const setup = op === "setup_repositories";
  const limit = setup ? Math.min(args.limit ?? 100, 100) : 30;
  for (let page = 1; page <= 10; page++) {
    const current = listing ? (setup ? Number(args.cursor ?? 1) : (args.page ?? 1)) : page;
    requireValue(Number.isInteger(current) && current >= 1 && current <= (setup ? 100 : 10));
    if (i === results.length) {
      const query = { page: current, per_page: limit };
      return id
        ? call("user_repositories", { installation: id }, query)
        : call("repositories", {}, query);
    }
    const rows = results[i++]?.repositories;
    requireValue(Array.isArray(rows) && rows.length <= limit);
    const repositories = rows.map((row) => {
      requireValue(same(row?.owner?.login, owner) && segment(row.name));
      return {
        repo: row.name,
        default_branch: row.default_branch,
        full_name: owner + "/" + row.name,
        description: row.description,
      };
    });
    if (setup) requireValue(rows.length > 0);
    if (listing) return project(op, { repositories }, { ...args, owner, page: current });
    if (!rows.some((row) => same(row.name, repo))) {
      requireValue(rows.length === limit);
      continue;
    }
    const base = { owner, repo },
      full = owner + "/" + repo;
    if (i === results.length) {
      switch (op) {
        case "commit":
          return call(op, { ...base, sha: args.sha });
        case "compare":
          return call(op, { ...base, range: args.base + "..." + args.head });
        case "search":
          return call(op, {}, { q: args.query + " repo:" + full, per_page: 10 });
        case "contents":
          return call(op, { ...base, path: args.path }, ref ? { ref } : {});
        case "checks":
          return call(
            op,
            { ...base, ref },
            { per_page: 50, page: checksPage, filter: checksFilter },
          );
        case "pulls":
        case "issues":
          return call(op, base, { state: args.state ?? "open", sort: "updated", per_page: 20 });
        case "files":
          return call(op, { ...base, number }, { per_page: 20 });
        case "issue":
        case "pull":
          return call(op, { ...base, number });
        default:
          throw new Error("Unknown read");
      }
    }
    requireValue(results.length === i + 1);
    let data = results[i];
    if (op === "pull" || op === "issue") requireValue(data?.number === number);
    if (op === "search") {
      requireValue(
        Array.isArray(data?.items) &&
          data.items.every((r: any) => same(r?.repository?.full_name, full)),
      );
      data.items = data.items.filter((r: any) => path(r.path));
    }
    if (op === "commit" || op === "compare") {
      requireValue(Array.isArray(data?.files));
      data = { ...data, files: data.files.filter((row: any) => path(row?.filename)) };
    }
    if (op === "contents") data = excerpt(data, args);
    return project(op, data, { ...args, start: args.start_line ?? 1 });
  }
  throw new Error("Repository unavailable");
}
