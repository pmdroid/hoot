import type { Call, Invocation, Step } from "../../packages/sdk";
import { absoluteRange, iso } from "../window";
import { decimalId, fullSha, path, project, RUN_STATUSES } from "./projection";
import { searchQuery } from "./query";

const RUN_STATUS_SET = new Set<string>(RUN_STATUSES);
const INSTALLATION_PAGE_SIZE = 100;
const INSTALLATION_PAGES = 3;
const SETUP_REPOSITORY_PAGE_SIZE = 30;

const segment = (s: unknown): s is string =>
  typeof s === "string" && /^[a-zA-Z0-9._-]{1,100}$/.test(s) && s !== "." && s !== "..";
const revision = (value: unknown) => typeof value === "string" && /^[0-9a-f]{7,40}$/.test(value);
const tagName = (value: unknown) =>
  typeof value === "string" && /^(?!\.$)(?!.*\.\.)[A-Za-z0-9._-]{1,100}$/.test(value);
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
    requireValue(results.length <= INSTALLATION_PAGES);
    for (const rows of results) {
      requireValue(Array.isArray(rows) && rows.length <= INSTALLATION_PAGE_SIZE);
      const match = rows.find(
        (row) => same(row?.account?.login, owner) && row.suspended_at == null,
      );
      if (match) return { done: { data: { id: decimalId(match.id) }, link: "" } };
      requireValue(rows.length === INSTALLATION_PAGE_SIZE);
    }
    requireValue(results.length < INSTALLATION_PAGES);
    return call(
      op,
      {},
      {
        per_page: INSTALLATION_PAGE_SIZE,
        ...(results.length ? { page: results.length + 1 } : {}),
      },
    );
  }
  const listing = op === "repositories" || op === "setup_repositories";
  const { repo, number, git_ref: ref } = args;
  if (op === "commit" || op === "commit_pulls" || op === "statuses")
    requireValue(revision(args.sha));
  if (op === "compare") requireValue(revision(args.base) && revision(args.head));
  if (!listing) requireValue(segment(repo));
  if (op === "contents") requireValue(path(args.path));
  if (ref !== undefined || op === "checks" || op === "commits")
    requireValue(typeof ref === "string" && ref.length <= 200 && ref.split("/").every(segment));
  const checksPage = args.page === undefined ? 1 : args.page;
  const checksFilter = args.filter === undefined ? "latest" : args.filter;
  if (op === "checks") {
    requireValue(Number.isInteger(checksPage) && checksPage >= 1 && checksPage <= 10);
    requireValue(checksFilter === "latest" || checksFilter === "all");
    if (checksPage > 1) requireValue(fullSha(ref));
  }
  const wfPage = args.page ?? 1;
  if (op === "workflows") requireValue(Number.isInteger(wfPage) && wfPage >= 1 && wfPage <= 10);
  if (op === "run") requireValue(typeof args.run_id === "string" && decimalId(args.run_id));
  let attNum = 1,
    jobsPage = 1;
  if (op === "attempt" || op === "jobs") {
    requireValue(typeof args.run_id === "string" && decimalId(args.run_id));
    attNum = args.attempt;
    requireValue(Number.isInteger(attNum) && attNum >= 1 && attNum <= 50);
    jobsPage = args.page ?? 1;
    if (op === "jobs") requireValue(Number.isInteger(jobsPage) && jobsPage >= 1 && jobsPage <= 20);
  }
  if (op === "job") requireValue(typeof args.job_id === "string" && decimalId(args.job_id));
  let runsStart = "",
    runsEnd = "",
    runsPage = 1;
  if (op === "runs") {
    const range = absoluteRange(args.start, args.end, 1440);
    [runsStart, runsEnd] = [iso(range.start), iso(range.end)];
    runsPage = args.page ?? 1;
    requireValue(Number.isInteger(runsPage) && runsPage >= 1 && runsPage <= 20);
    if (args.branch !== undefined)
      requireValue(
        typeof args.branch === "string" &&
          args.branch.length <= 200 &&
          args.branch.split("/").every(segment),
      );
    if (args.event !== undefined)
      requireValue(typeof args.event === "string" && /^[a-z][a-z0-9_]{0,49}$/.test(args.event));
    if (args.status !== undefined)
      requireValue(typeof args.status === "string" && RUN_STATUS_SET.has(args.status));
    if (args.head_sha !== undefined) requireValue(fullSha(args.head_sha));
    if (args.workflow_id !== undefined)
      requireValue(typeof args.workflow_id === "string" && decimalId(args.workflow_id));
  }
  let commitsSince: string | null = null,
    commitsUntil: string | null = null,
    commitsPage = 1;
  const login = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$/;
  let commentsPage = 1,
    labelsPage = 1,
    milestonesState = "open",
    reviewsPage = 1,
    threadsPage = 1,
    searchPage = 1,
    searchTimeField: "created" | "updated" | "merged" | null = null,
    searchStart: string | null = null,
    searchEnd: string | null = null,
    searchLabels: string[] | undefined,
    searchKind: "issue" | "pr" = "issue";
  if (op === "comments") {
    requireValue(Number.isInteger(number) && number >= 1 && number <= 4294967295);
    commentsPage = args.page ?? 1;
    requireValue(Number.isInteger(commentsPage) && commentsPage >= 1 && commentsPage <= 20);
  }
  if (op === "reviews") {
    requireValue(Number.isInteger(number) && number >= 1 && number <= 4294967295);
    reviewsPage = args.page ?? 1;
    requireValue(Number.isInteger(reviewsPage) && reviewsPage >= 1 && reviewsPage <= 20);
  }
  if (op === "review_comments") {
    requireValue(Number.isInteger(number) && number >= 1 && number <= 4294967295);
    threadsPage = args.page ?? 1;
    requireValue(Number.isInteger(threadsPage) && threadsPage >= 1 && threadsPage <= 5);
  }
  if (op === "labels") {
    labelsPage = args.page ?? 1;
    requireValue(Number.isInteger(labelsPage) && labelsPage >= 1 && labelsPage <= 10);
  }
  if (op === "milestones") {
    milestonesState = args.state ?? "open";
    requireValue(["open", "closed", "all"].includes(milestonesState));
  }
  if (op === "search_issues") {
    searchKind = args.kind === "pr" ? "pr" : "issue";
    if (args.kind !== undefined) requireValue(args.kind === "pr");
    if (args.text !== undefined)
      requireValue(
        typeof args.text === "string" && args.text.length >= 1 && args.text.length <= 200,
      );
    if (args.in !== undefined) requireValue(["title", "body", "comments"].includes(args.in));
    if (args.state !== undefined)
      requireValue(
        searchKind === "pr"
          ? ["open", "closed", "merged", "all"].includes(args.state)
          : ["open", "closed", "all"].includes(args.state),
      );
    for (const name of ["author", "assignee", "review_requested", "reviewed_by"])
      if (args[name] !== undefined)
        requireValue(typeof args[name] === "string" && login.test(args[name]));
    for (const name of ["base", "head"])
      if (args[name] !== undefined)
        requireValue(
          typeof args[name] === "string" &&
            args[name].length <= 200 &&
            args[name].split("/").every(segment),
        );
    if (typeof args.labels === "string")
      searchLabels = args.labels.split(",").map((label: string) => label.trim());
    else if (Array.isArray(args.labels)) searchLabels = args.labels;
    if (args.labels !== undefined)
      requireValue(
        searchLabels !== undefined &&
          searchLabels.length >= 1 &&
          searchLabels.length <= 5 &&
          searchLabels.every(
            (label) => typeof label === "string" && label.length >= 1 && label.length <= 50,
          ),
      );
    if (args.milestone !== undefined)
      requireValue(
        typeof args.milestone === "string" &&
          args.milestone.length >= 1 &&
          args.milestone.length <= 100,
      );
    if (args.time_field !== undefined)
      requireValue(
        searchKind === "pr"
          ? ["created", "updated", "merged"].includes(args.time_field)
          : args.time_field === "created" || args.time_field === "updated",
      );
    const hasTime =
      args.time_field !== undefined || args.start !== undefined || args.end !== undefined;
    if (hasTime) {
      requireValue(
        args.time_field !== undefined && args.start !== undefined && args.end !== undefined,
      );
      const range = absoluteRange(args.start, args.end, 31 * 24 * 60);
      searchTimeField = args.time_field;
      searchStart = iso(range.start);
      searchEnd = iso(range.end);
    }
    searchPage = args.page ?? 1;
    requireValue(Number.isInteger(searchPage) && searchPage >= 1 && searchPage <= 50);
  }
  let annotationsPage = 1;
  if (op === "annotations") {
    requireValue(typeof args.check_run_id === "string" && decimalId(args.check_run_id));
    annotationsPage = args.page ?? 1;
    requireValue(Number.isInteger(annotationsPage) && annotationsPage >= 1 && annotationsPage <= 5);
  }
  let statusesPage = 1;
  if (op === "statuses") {
    statusesPage = args.page ?? 1;
    requireValue(Number.isInteger(statusesPage) && statusesPage >= 1 && statusesPage <= 5);
  }
  let releasesPage = 1,
    deploymentsPage = 1;
  if (op === "releases") {
    releasesPage = args.page ?? 1;
    requireValue(Number.isInteger(releasesPage) && releasesPage >= 1 && releasesPage <= 10);
  }
  if (op === "release_tag" || op === "tag_commit") requireValue(tagName(args.tag));
  if (op === "deployments") {
    deploymentsPage = args.page ?? 1;
    requireValue(
      Number.isInteger(deploymentsPage) && deploymentsPage >= 1 && deploymentsPage <= 20,
    );
    if (args.environment !== undefined)
      requireValue(
        typeof args.environment === "string" &&
          args.environment.length >= 1 &&
          args.environment.length <= 100 &&
          !/[\p{Cc}]/u.test(args.environment),
      );
    if (args.sha !== undefined) requireValue(revision(args.sha));
  }
  if (op === "deployment_statuses")
    requireValue(typeof args.deployment_id === "string" && decimalId(args.deployment_id));
  if (op === "commits") {
    requireValue((args.since === undefined) === (args.until === undefined));
    if (args.since !== undefined) {
      const range = absoluteRange(args.since, args.until, 10080);
      [commitsSince, commitsUntil] = [iso(range.start), iso(range.end)];
    }
    if (args.path !== undefined) requireValue(path(args.path));
    commitsPage = args.page ?? 1;
    requireValue(Number.isInteger(commitsPage) && commitsPage >= 1 && commitsPage <= 20);
    if (commitsPage > 1) requireValue(fullSha(ref));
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
  const limit = setup
    ? Math.min(args.limit ?? SETUP_REPOSITORY_PAGE_SIZE, SETUP_REPOSITORY_PAGE_SIZE)
    : 30;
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
    if (setup) {
      requireValue(rows.length > 0);
      const total = results[i - 1]?.total_count;
      const more =
        Number.isSafeInteger(total) && total >= rows.length
          ? (current - 1) * limit + rows.length < total
          : rows.length === limit;
      return project(op, { repositories, more }, { ...args, owner, page: current, limit });
    }
    if (listing) return project(op, { repositories }, { ...args, owner, page: current });
    const matched = rows.find((row) => same(row.name, repo));
    if (!matched) {
      requireValue(rows.length === limit);
      continue;
    }
    const base = { owner, repo },
      full = owner + "/" + repo;
    if (op === "contents") {
      const steps = results.slice(i);
      let sha = ref;
      if (!fullSha(sha)) {
        const target = ref ?? matched.default_branch;
        requireValue(
          typeof target === "string" && target.length <= 200 && target.split("/").every(segment),
        );
        if (!steps.length) return call("commit", { ...base, sha: target });
        sha = steps.shift()?.sha;
        requireValue(fullSha(sha));
        if (typeof ref === "string" && revision(ref)) requireValue(sha.startsWith(ref.toLowerCase()));
      }
      if (!steps.length) return call("contents_rest", { ...base, path: args.path }, { ref: sha });
      requireValue(steps.length === 1);
      return project(op, excerpt(steps[0], args), { ...args, owner, start: args.start_line ?? 1 });
    }
    if (op === "runs") {
      const query = (p: number) => {
        const q: Record<string, unknown> = {
          per_page: 50,
          page: p,
          created: runsStart + ".." + runsEnd,
        };
        for (const k of ["branch", "event", "status", "head_sha"])
          if (args[k] !== undefined) q[k] = args[k];
        return q;
      };
      const pages = results.slice(i);
      requireValue(pages.length <= 6 && results.length <= 12);
      if (!pages.length) return call(op, base, query(runsPage));
      let rawCount = 0;
      for (const p of pages) {
        requireValue(Array.isArray(p?.workflow_runs));
        rawCount += p.workflow_runs.length;
      }
      const last = pages[pages.length - 1],
        lastLen = last.workflow_runs.length,
        raw = last?.total_count;
      const total = Number.isSafeInteger(raw) && raw >= 0 ? raw : null;
      const next = runsPage + pages.length;
      const more =
        lastLen > 0 && (total === null ? lastLen >= 50 : (runsPage - 1) * 50 + rawCount < total);
      const outArgs = { ...args, start: runsStart, end: runsEnd, page: runsPage };
      if (more && pages.length < 6 && next <= 20)
        return results.length < 12
          ? call(op, base, query(next))
          : project(op, { pages, budget_stopped: true }, outArgs);
      return project(op, { pages, budget_stopped: false }, outArgs);
    }
    if (op === "jobs") {
      const pages = results.slice(i);
      requireValue(pages.length <= 4 && results.length <= 12);
      const params = { ...base, run_id: args.run_id, attempt: attNum };
      if (!pages.length)
        return call(op, params, { per_page: 50, page: jobsPage });
      let rawCount = 0;
      for (const p of pages) {
        requireValue(Array.isArray(p?.jobs));
        rawCount += p.jobs.length;
      }
      const last = pages[pages.length - 1],
        lastLen = last.jobs.length,
        raw = last?.total_count;
      const total = Number.isSafeInteger(raw) && raw >= 0 ? raw : null;
      const next = jobsPage + pages.length;
      const more =
        lastLen > 0 && (total === null ? lastLen >= 50 : (jobsPage - 1) * 50 + rawCount < total);
      const outArgs = { ...args, page: jobsPage };
      if (more && pages.length < 4 && next <= 20)
        return results.length < 12
          ? call(op, params, { per_page: 50, page: next })
          : project(op, { pages, budget_stopped: true }, outArgs);
      return project(op, { pages, budget_stopped: false }, outArgs);
    }
    if (op === "commits") {
      const pinned = fullSha(ref);
      const raw = results.slice(i);
      const query = (sha: string) => {
        const q: Record<string, unknown> = { sha, per_page: 30, page: commitsPage };
        if (commitsSince !== null) q.since = commitsSince;
        if (commitsUntil !== null) q.until = commitsUntil;
        if (args.path !== undefined) q.path = args.path;
        return q;
      };
      if (!raw.length)
        return pinned
          ? call(op, base, query(ref as string))
          : call(op, base, { sha: ref as string, per_page: 1 });
      if (!pinned && raw.length === 1) {
        const pin = raw[0];
        requireValue(Array.isArray(pin) && pin.length === 1 && fullSha(pin[0]?.sha));
        return call(op, base, query(pin[0].sha));
      }
      requireValue(raw.length <= 2 && results.length <= 12);
      const data = raw[raw.length - 1];
      let tip: string;
      if (pinned) {
        requireValue(raw.length === 1);
        tip = ref as string;
      } else {
        requireValue(raw.length === 2);
        const pin = raw[0];
        requireValue(Array.isArray(pin) && pin.length === 1 && fullSha(pin[0]?.sha));
        tip = pin[0].sha;
      }
      requireValue(Array.isArray(data) && data.length <= 30);
      return project(op, data, {
        ...args,
        tip_sha: tip,
        page: commitsPage,
        since: commitsSince,
        until: commitsUntil,
      });
    }
    if (i === results.length) {
      switch (op) {
        case "commit":
          return call(op, { ...base, sha: args.sha });
        case "compare":
          return call(op, { ...base, range: args.base + "..." + args.head });
        case "search":
          return call(
            "search_rest",
            {},
            { q: args.query + " repo:" + full, per_page: 10 },
          );
        case "checks":
          return call(
            op,
            { ...base, ref },
            { per_page: 50, page: checksPage, filter: checksFilter },
          );
        case "workflows":
          return call(op, base, { per_page: 30, page: wfPage });
        case "run":
          return call(op, { ...base, run_id: args.run_id });
        case "attempt":
          return call(op, { ...base, run_id: args.run_id, attempt: attNum });
        case "job":
          return call(op, { ...base, job_id: args.job_id });
        case "commit_pulls":
          return call(op, { ...base, sha: args.sha });
        case "statuses":
          return call(
            op,
            { ...base, sha: args.sha },
            { per_page: 100, page: statusesPage },
          );
        case "annotations":
          return call(
            op,
            { ...base, check_run_id: args.check_run_id },
            { per_page: 50, page: annotationsPage },
          );
        case "search_issues":
          return call(
            op,
            {},
            {
              q: searchQuery(searchKind, owner, repo, {
                text: args.text,
                in: args.in,
                state: args.state,
                author: args.author,
                assignee: args.assignee,
                base: args.base,
                head: args.head,
                review_requested: args.review_requested,
                reviewed_by: args.reviewed_by,
                labels: searchLabels,
                milestone: args.milestone,
                time_field: searchTimeField ?? undefined,
                start: searchStart ?? undefined,
                end: searchEnd ?? undefined,
              }),
              per_page: 20,
              page: searchPage,
            },
          );
        case "comments":
          return call(
            "comments_rest",
            { ...base, number },
            { per_page: 20, page: commentsPage },
          );
        case "labels":
          return call(op, base, { per_page: 100, page: labelsPage });
        case "milestones":
          return call(op, base, { state: milestonesState, per_page: 30 });
        case "reviews":
          return call(
            "reviews_rest",
            { ...base, number },
            { per_page: 30, page: reviewsPage },
          );
        case "review_comments":
          return call(
            op,
            { ...base, number },
            { per_page: 100, page: threadsPage },
          );
        case "releases":
          return call(op, base, { per_page: 30, page: releasesPage });
        case "release_tag":
          return call("release_tag_rest", { ...base, tag: args.tag });
        case "tag_commit":
          return call(op, { ...base, ref: "tags/" + args.tag });
        case "environments":
          return call(op, base, { per_page: 30 });
        case "deployments": {
          const query: Record<string, unknown> = { per_page: 30, page: deploymentsPage };
          if (args.environment !== undefined) query.environment = args.environment;
          if (args.sha !== undefined) query.sha = args.sha;
          return call(op, base, query);
        }
        case "deployment_statuses":
          return call(
            op,
            { ...base, deployment_id: args.deployment_id },
            { per_page: 100 },
          );
        case "pulls":
        case "issues":
          return call(`${op}_rest`, base, {
            state: args.state ?? "open",
            sort: "updated",
            per_page: 20,
          });
        case "files":
          return call("files_rest", { ...base, number }, { per_page: 20 });
        case "issue":
        case "pull":
          return call(`${op}_rest`, { ...base, number });
        default:
          throw new Error("Unknown read");
      }
    }
    requireValue(results.length === i + 1);
    let data = results[i];
    if (op === "pull" || op === "issue") requireValue(data?.number === number);
    if (op === "run") requireValue(decimalId(data?.id) === args.run_id);
    if (op === "attempt")
      requireValue(decimalId(data?.id) === args.run_id && data?.run_attempt === attNum);
    if (op === "job") requireValue(decimalId(data?.id) === args.job_id);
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
    if (
      [
        "commit_pulls",
        "statuses",
        "annotations",
        "comments",
        "labels",
        "milestones",
        "reviews",
        "review_comments",
        "releases",
        "deployments",
        "deployment_statuses",
      ].includes(op)
    )
      requireValue(Array.isArray(data));
    if (op === "search_issues")
      requireValue(data !== null && typeof data === "object" && Array.isArray(data.items));
    if (op === "environments")
      requireValue(data !== null && typeof data === "object" && Array.isArray(data.environments));
    if (op === "release_tag" || op === "tag_commit")
      requireValue(data !== null && typeof data === "object" && !Array.isArray(data));
    const outArgs: Record<string, unknown> = { ...args, owner };
    if (op === "search_issues") {
      outArgs.page = searchPage;
      outArgs.kind = searchKind;
      outArgs.time_field = searchTimeField;
      outArgs.start = searchStart;
      outArgs.end = searchEnd;
    }
    if (op === "statuses") outArgs.page = statusesPage;
    if (op === "annotations") outArgs.page = annotationsPage;
    if (op === "comments") outArgs.page = commentsPage;
    if (op === "labels") outArgs.page = labelsPage;
    if (op === "milestones") outArgs.state = milestonesState;
    if (op === "reviews") outArgs.page = reviewsPage;
    if (op === "review_comments") outArgs.page = threadsPage;
    if (op === "releases") outArgs.page = releasesPage;
    if (op === "deployments") outArgs.page = deploymentsPage;
    return project(op, data, outArgs);
  }
  throw new Error("Repository unavailable");
}
