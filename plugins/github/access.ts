import { credential, defineAccess, http } from "../../packages/sdk/access";
import { mcpOrigin, mcpRoute, mcpTools } from "./mcp";

const origin = "https://api.github.com";
const repo = "/repos/{owner}/{repo}";
const get = (route: string, ...query: string[]) =>
  http.get(origin, route, { query, maxBytes: 1048576 });
const mcp = (tool: string) =>
  http.mcp("read", mcpOrigin, mcpRoute, { mcpTool: tool, maxBytes: 1048576 });
const list = (path: string) => get(repo + path, "per_page", "state", "sort");
const pages = (path: string) => get(path, "per_page", "page");
export default defineAccess({
  plugin: "github",
  noteLinks: {
    "https://github.com/{owner}/{repo}/pull/{number}": "GitHub pull request",
    "https://github.com/{owner}/{repo}/issues/{number}": "GitHub issue",
    "https://github.com/{owner}/{repo}/actions/runs/{number}": "GitHub workflow run",
    "https://github.com/{owner}/{repo}": "GitHub repository",
  },
  origins: [origin, mcpOrigin],
  credential: credential.privateKey({
    issuerLabel: "App ID",
    extraFields: [{ name: "installation", kind: "text", label: "Installation ID", max_bytes: 20 }],
    exchange: {
      origin,
      route: "/app/installations/{installation}/access_tokens",
      tokenField: "token",
    },
  }),
  connection: {
    resource: "owner",
    oauth: "github_oauth",
    discovery: "setup_installations",
    prerequisites: [
      "installations",
      "repositories",
      "user_repositories",
      "commit",
      "search_rest",
      "contents_rest",
      "pulls_rest",
      "issues_rest",
      "pull_rest",
      "issue_rest",
      "files_rest",
      "comments_rest",
      "reviews_rest",
      "release_tag_rest",
    ],
    headers: { "X-GitHub-Api-Version": "2022-11-28" },
    exchange_body: {
      permissions: { contents: "read", issues: "read", pull_requests: "read", checks: "read" },
    },
    exchange_extra: {
      workflows: { permissions: { actions: "read" } },
      runs: { permissions: { actions: "read" } },
      run: { permissions: { actions: "read" } },
      attempt: { permissions: { actions: "read" } },
      jobs: { permissions: { actions: "read" } },
      job: { permissions: { actions: "read" } },
      statuses: { permissions: { statuses: "read" } },
      environments: { permissions: { actions: "read" } },
      deployments: { permissions: { deployments: "read" } },
      deployment_statuses: { permissions: { deployments: "read" } },
    },
    exhausted_header: "x-ratelimit-remaining",
    omit: ["patch", "url", "_links", "*_url"],
    patterns: {
      owner: "[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,37}[a-zA-Z0-9])?",
      repo: "[a-zA-Z0-9._-]{1,100}",
      number: "[1-9][0-9]{0,9}",
      run_id: "[1-9][0-9]{0,19}",
      attempt: "(?:[1-9]|[1-4][0-9]|50)",
      job_id: "[1-9][0-9]{0,19}",
      check_run_id: "[1-9][0-9]{0,19}",
      sha: "[0-9a-f]{7,40}",
      tag: "(?!\\.$)(?!.*\\.\\.)[A-Za-z0-9._-]{1,100}",
      deployment_id: "[1-9][0-9]{0,19}",
    },
    labels: {
      default: "{owner}/{repo}",
      pull: "{owner}/{repo} PR #{number}",
      issue: "{owner}/{repo} Issue #{number}",
      run: "{owner}/{repo} Run #{run_id}",
      attempt: "{owner}/{repo} Run #{run_id} Attempt {attempt}",
      jobs: "{owner}/{repo} Run #{run_id} Attempt {attempt}",
    },
    paths: { contents_rest: "path", checks: "ref", tag_commit: "ref", commit: "sha" },
    citations: Object.fromEntries(
      [
        "commit",
        "compare",
        "search",
        "contents",
        "pulls",
        "pull",
        "issues",
        "issue",
        "files",
        "checks",
        "workflows",
        "runs",
        "run",
        "attempt",
        "jobs",
        "job",
        "commits",
        "commit_pulls",
        "statuses",
        "annotations",
        "search_issues",
        "comments",
        "labels",
        "milestones",
        "reviews",
        "review_comments",
        "releases",
        "release_tag",
        "tag_commit",
        "environments",
        "deployments",
        "deployment_statuses",
      ].map((op) => [
        op,
        "https://github.com/{owner}/{repo}" +
          (op === "pull" || op === "reviews" || op === "review_comments"
            ? "/pull/{number}"
            : op === "issue"
              ? "/issues/{number}"
              : op === "run"
                ? "/actions/runs/{run_id}"
                : op === "attempt" || op === "jobs"
                  ? "/actions/runs/{run_id}/attempts/{attempt}"
                  : op === "job"
                    ? "/actions/runs"
                    : op === "commit_pulls"
                      ? "/commit/{sha}"
                      : op === "comments"
                        ? "/issues/{number}"
                        : ""),
      ]),
    ),
  },
  operations: {
    setup_installations: get("/app/installations", "per_page"),
    installations: get("/user/installations", "per_page"),
    user_repositories: pages("/user/installations/{installation}/repositories"),
    repositories: pages("/installation/repositories"),
    setup_repositories: pages("/installation/repositories"),
    search: mcp(mcpTools.search),
    contents: mcp(mcpTools.contents),
    pulls: mcp(mcpTools.pulls),
    issues: mcp(mcpTools.issues),
    pull: mcp(mcpTools.pull),
    issue: mcp(mcpTools.issue),
    files: mcp(mcpTools.files),
    search_rest: get("/search/code", "q", "per_page"),
    contents_rest: get(repo + "/contents/{path}", "ref"),
    pulls_rest: list("/pulls"),
    issues_rest: list("/issues"),
    pull_rest: get(repo + "/pulls/{number}"),
    issue_rest: get(repo + "/issues/{number}"),
    files_rest: get(repo + "/pulls/{number}/files", "per_page"),
    commit: get(repo + "/commits/{sha}"),
    compare: get(repo + "/compare/{range}"),
    checks: get(repo + "/commits/{ref}/check-runs", "per_page", "page", "filter"),
    workflows: pages(repo + "/actions/workflows"),
    runs: get(
      repo + "/actions/runs",
      ..."per_page,page,created,branch,event,status,head_sha".split(","),
    ),
    run: get(repo + "/actions/runs/{run_id}"),
    attempt: get(repo + "/actions/runs/{run_id}/attempts/{attempt}"),
    jobs: pages(repo + "/actions/runs/{run_id}/attempts/{attempt}/jobs"),
    job: get(repo + "/actions/jobs/{job_id}"),
    commits: get(repo + "/commits", "sha", "since", "until", "path", "per_page", "page"),
    commit_pulls: get(repo + "/commits/{sha}/pulls"),
    statuses: get(repo + "/commits/{sha}/statuses", "per_page", "page"),
    annotations: get(repo + "/check-runs/{check_run_id}/annotations", "per_page", "page"),
    search_issues: get("/search/issues", "q", "per_page", "page"),
    comments: mcp(mcpTools.comments),
    comments_rest: get(repo + "/issues/{number}/comments", "per_page", "page"),
    labels: pages(repo + "/labels"),
    milestones: get(repo + "/milestones", "state", "per_page"),
    reviews: mcp(mcpTools.reviews),
    reviews_rest: get(repo + "/pulls/{number}/reviews", "per_page", "page"),
    review_comments: get(repo + "/pulls/{number}/comments", "per_page", "page"),
    releases: get(repo + "/releases", "per_page", "page"),
    release_tag: mcp(mcpTools.release_tag),
    release_tag_rest: get(repo + "/releases/tags/{tag}"),
    tag_commit: get(repo + "/commits/{ref}"),
    environments: get(repo + "/environments", "per_page"),
    deployments: get(repo + "/deployments", "environment", "sha", "per_page", "page"),
    deployment_statuses: get(repo + "/deployments/{deployment_id}/statuses", "per_page"),
  },
});
