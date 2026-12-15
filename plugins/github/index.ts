import { defineRestPlugin } from "../../packages/sdk";
const clip = (s: unknown, max: number) =>
  typeof s === "string" ? Array.from(s).slice(0, max).join("") : "";
const brief = (row: any) => ({
  number: row.number,
  title: clip(row.title, 180),
  state: row.state ?? null,
  author: row.user?.login ?? null,
  updated: row.updated_at ?? null,
});
function list(pulls: boolean) {
  return {
    plan: () => ({ limit: 20 }),
    project: (rows: any[]) => {
      if (!Array.isArray(rows)) throw Error("missing list");
      return {
        items: rows
          .filter((i) => pulls || i.pull_request == null)
          .slice(0, 10)
          .map(brief),
        possibly_more: rows.length > 10,
      };
    },
  };
}
const detail = {
  project: (v: any) => ({
    summary: brief(v),
    body: clip(v.body, 2000),
    draft: v.draft ?? null,
    merged: v.merged ?? null,
    head_sha: v.head?.sha ?? null,
    base: v.base?.ref ?? null,
    changed_files: v.changed_files ?? null,
  }),
};
export default defineRestPlugin("github", {
  repositories: {
    project: (rows, a) => ({
      owner: a.owner,
      page: a.page,
      possibly_more: rows.length === 30,
      repositories: rows,
    }),
  },
  search: {
    plan: () => ({ limit: 10 }),
    project: (d) => ({
      paths: d.paths.slice(0, 10),
      total: d.total_count,
      incomplete: d.incomplete_results,
    }),
  },
  contents: {
    project: (d, a) => {
      let text = "",
        long_lines_clipped = false,
        bytes = 0,
        i = 0;
      while (i < d.lines.length && i < 120 && bytes < 5000) {
        const line = d.lines[i++],
          part = clip(line, 500);
        long_lines_clipped ||= line !== part;
        text += part + "\n";
        bytes += encodeURIComponent(part).replace(/%../g, "x").length + 1;
      }
      return {
        path: a.path,
        sha: d.sha,
        start_line: a.start,
        text,
        more: i < d.lines.length,
        long_lines_clipped,
      };
    },
  },
  pulls: list(true),
  issues: list(false),
  pull: detail,
  issue: detail,
  files: {
    plan: () => ({ limit: 20 }),
    project: (rows) => ({
      files: rows
        .slice(0, 20)
        .map((f: any) => ({
          path: f.filename,
          status: f.status,
          changes: f.changes,
        })),
      limit: 20,
    }),
  },
  checks: {
    plan: () => ({ limit: 20 }),
    project: (d) => ({
      total: d.total_count,
      checks: d.check_runs
        .slice(0, 20)
        .map((r: any) => ({
          name: r.name,
          status: r.status,
          conclusion: r.conclusion ?? null,
        })),
    }),
  },
});
