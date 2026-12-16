import { defineHttpPlugin } from "@pmdroid/hoot";
function required(value: unknown, pattern: RegExp): string {
  if (typeof value !== "string" || !pattern.test(value)) throw Error("Invalid Cursor field");
  return value;
}
const agent = (id: unknown) => required(id, /^bc-[A-Za-z0-9_-]{1,77}$/);
const run = (id: unknown) => required(id, /^run-[A-Za-z0-9_-]{1,124}$/);
const status = (value: unknown) => required(value, /^[A-Z_]{1,48}$/);
const repo = /^[A-Za-z0-9][A-Za-z0-9-]{0,38}\/[A-Za-z0-9_][A-Za-z0-9._-]{0,99}$/;
const web = (id: string) => "https://cursor.com/agents/" + id;
function rows(data: any): any[] {
  if (!Array.isArray(data?.items)) throw Error("Invalid Cursor list");
  return data.items;
}
function task(r: any, expected: unknown) {
  const id = agent(r.agentId);
  if (id !== agent(expected)) throw Error("Unexpected agent");
  return {
    identifier: id,
    agent_id: id,
    run_id: run(r.id),
    status: status(r.status),
    agent_url: web(id),
  };
}
export default defineHttpPlugin("cursor", {
  models: {
    project: (d) => ({
      models: rows(d)
        .slice(0, 80)
        .map((m) => required(m.id, /^[^\s]{1,128}$/)),
    }),
  },
  repositories: {
    project: (d, a) => {
      const target = a.repository ? required(a.repository, repo).toLowerCase() : null;
      const items = rows(d)
        .map((r) => r.url)
        .filter(
          (u) =>
            typeof u === "string" &&
            u.startsWith("https://github.com/") &&
            repo.test(u.slice(19)) &&
            (!target || u.slice(19).toLowerCase() === target),
        );
      return {
        repositories: items.slice(0, 100),
        more: items.length > 100 || Boolean(d.nextCursor || d.hasMore || d.partial),
      };
    },
  },
  agents: {
    plan: (a) => ({ query: { limit: 20, ...(a.cursor ? { cursor: a.cursor } : {}) } }),
    project: (d) => ({
      agents: rows(d).map((a) => ({
        agent_id: agent(a.id),
        name: String(a.name ?? "").slice(0, 100),
        latest_run_id: a.latestRunId ? run(a.latestRunId) : null,
      })),
      next_cursor: d.nextCursor ?? null,
    }),
  },
  launch: {
    plan: (a) => ({
      body: {
        prompt: { text: a.prompt },
        repos: [
          {
            url: "https://github.com/" + required(a.repository, repo),
            ...(a.ref ? { startingRef: a.ref } : {}),
          },
        ],
        ...(a.model ? { model: { id: a.model } } : {}),
        workOnCurrentBranch: false,
        autoCreatePR: true,
      },
    }),
    project: (d) => task(d.run, d.agent.id),
  },
  followup: {
    plan: (a) => ({ body: { prompt: { text: a.prompt } } }),
    project: (d, a) => task(d.run, a.agent_id),
  },
  status: {
    project: (d, a) => {
      const t = task(d, a.agent_id);
      if (t.run_id !== run(a.run_id)) throw Error("Unexpected run");
      const result = typeof d.result === "string" ? d.result : "";
      const branches = d.git?.branches ?? [];
      return {
        ...t,
        result: result.slice(0, 4000),
        truncated: result.length > 4000 || branches.length > 10,
        branches: branches.slice(0, 10).map((b: any) => ({
          repository: String(b.repoUrl).slice(0, 200),
          branch: typeof b.branch === "string" ? b.branch.slice(0, 200) : null,
          pr_url:
            typeof b.prUrl === "string" &&
            /^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/pull\/[1-9][0-9]*$/.test(b.prUrl) &&
            b.prUrl.startsWith("https://" + b.repoUrl + "/pull/")
              ? b.prUrl
              : null,
        })),
      };
    },
  },
  cancel: {
    plan: () => ({ body: {} }),
    project: (d, a) => {
      if (run(d.id) !== run(a.run_id)) throw Error("Unexpected cancellation");
      return { agent_id: agent(a.agent_id), run_id: d.id, cancelled: true };
    },
  },
});
