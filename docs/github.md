# GitHub setup

Use a dedicated GitHub App for one account or organization. Hoot signs requests on the server and uses short-lived read-only installation tokens. Slack remains the dashboard login.

`github_get_commit` and `github_compare_commits` use the existing read-only Contents permission to check which changes reached a deployed revision. No additional permission is needed.

## Configure the GitHub App

1. In [GitHub developer settings](https://github.com/settings/apps), open your GitHub App. Set **Setup URL** under **Post installation** to `https://hoot.example.com/auth/github/callback` using your public Hoot origin. Enable redirect on update. Leave **Request user authorization (OAuth) during installation** off. No webhook is needed.
2. Give **Contents**, **Issues**, **Pull requests** and **Checks** read-only repository permissions. Metadata comes with the app. Optionally grant **Actions** read-only for workflow, attempt and job history (`github_list_workflows`, `github_list_workflow_runs`, `github_get_workflow_run`, `github_get_workflow_run_attempt`, `github_list_workflow_jobs`, `github_get_workflow_job`) and environment names (`github_list_environments`, which GitHub's App permission table lists under Actions), **Commit statuses** read-only for `github_list_commit_statuses`, and **Deployments** read-only for deployment and deployment status history (`github_list_deployments`, `github_list_deployment_statuses`). Hoot requests those permissions only on the installation token exchange for the operations that need them; an installation missing one still uses the other GitHub tools, while only the affected tools fail closed. User OAuth connections also work when the App has the optional permissions.
3. Generate an RSA private key. As an admin over HTTPS, open **Apps → GitHub → GitHub App credentials**. Enter the numeric App ID, slug and owner login. Choose the PEM file (up to 8192 bytes) and save. Hoot encrypts it in PostgreSQL. Never paste the key into Slack or commit it.
4. Alternatively, mount the PEM read-only and configure all four environment variables before starting Hoot. Use the numeric App ID from General, the slug from `github.com/apps/<slug>` and the login of the intended installation account.

```sh
GITHUB_APP_ID=123456
GITHUB_APP_SLUG=hoot-team
GITHUB_APP_OWNER=your-organization
GITHUB_APP_PRIVATE_KEY_FILE=/run/secrets/hoot-github.pem
```

## Connect in Apps

1. As a Hoot admin, choose **Apps → GitHub → Install on GitHub**. Select the configured account on GitHub, choose **Only select repositories**, pick repositories and install. For an existing installation choose **Configure**, update access and save. Organization approval may be required.
2. Return via GitHub's redirect within ten minutes. Hoot checks the session, installation ID, account and repository visibility. If authorization expires or the workspace settings changed, start again in Apps.
3. Use a tool-capable model and approve GitHub separately for each channel under **Activation**. Rotating the key for the same installation preserves channel choices. Changes to repository selection on GitHub affect every channel sharing the installation.

PostgreSQL stores an encrypted installation binding for new connections. To rotate the key in Apps, save all four fields with the same ID and owner. Hoot checks the replacement against the bound installation. Verify repository access before revoking the old key. Older encrypted App credentials remain usable until reconnected. Disconnect in Apps before removing server configuration. Revoke access in GitHub to uninstall.

## Optional user OAuth

Enter the ID and secret in **GitHub user OAuth credentials** to authorize a user for an installed app. Deployments using only `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` can still authorize a user for an installed app. Register the same path as an OAuth callback, enable expiring tokens and enter the installation owner in Apps. Select the connection method in Apps even when both clients are configured.

## Ask Hoot

Try “Which repositories can you see?”, “Where is the Slack event handler in hoot?” or “What changed in PR 42 and which checks failed?” Hoot reads GitHub.com through the API. It does not clone repositories, run code, push commits or merge pull requests.

App installation setup checks up to three pages of 100 installations of the configured GitHub App for the selected owner. User OAuth checks the first 100 installations accessible to the authorizing user. Repository reads check up to ten pages of 30 repositories for the selected owner. Pass the repository name alone, without the owner or URL. Names allow 1–100 ASCII letters, digits, dots, underscores or hyphens, excluding `.` and `..`. Code search uses GitHub's default branch index. Keywords allow the same characters and spaces, up to 100 characters. Blank searches, paths and qualifiers such as `repo:` are rejected. File reads accept a branch or SHA and return bounded text excerpts. Lists and excerpts can be partial.

The GitHub tools run through the bundled [GitHub plugin](https://github.com/pmdroid/hoot/blob/main/plugins/github/index.ts). Hoot checks installation membership before every repository read and validates the repository, path and ref. It also decodes files, rejects binary and private key content and refreshes or signs credentials. The plugin chooses page sizes and keeps only shareable fields. Patches, raw check output, output summaries, job logs, API links and private response fields are never returned; annotation titles and messages are returned only after redaction. Excerpts stop at 120 lines, about 5000 bytes or 500 characters per line. Hoot removes patches and API links before the plugin sees a response. A read with more than 1 MiB remaining fails rather than returning a partial result. Check the GitHub App permissions, owner login and repository selection if data is missing. To remove access, disconnect GitHub in Apps and revoke the authorization in GitHub settings.

`github_list_checks` inspects one commit at read time, never a time interval. Each call fetches one page of 50 check runs (`page` 1–10, defaulting to 1; pages above 1 require a 40-character commit SHA as `git_ref`) with optional `filter` (`latest` default, or `all` to include superseded runs), pins the single `sha` across the page, counts all rows on the page by status/conclusion, and returns up to 20 rows ordered non-success first then newest first alongside `partial` and `coverage` (`scope`, `pages`, `seen`, `total`, `reason` such as `more_pages`, `row_cap`, or `unknown_total`). An empty or partial result is never treated as a pass.

`github_list_workflows`, `github_list_workflow_runs`, and `github_get_workflow_run` inspect GitHub Actions workflows and run history (requiring **Actions** read-only permission, available on user OAuth connections today). `github_list_workflow_runs` filters `created` over an explicit `start`..`end` window of at most 24 hours in UTC, reads up to 6 pages of 50 runs within the 12-request budget, deduplicates runs by ID across pages, echoes `counts` and up to 30 runs (non-success first, then newest first), and flags `search_cap` (above 1,000 matches), `more_pages`, `request_budget`, or `row_cap`; runs created before the window and re-run inside it are not included, and `branch` matches `head_branch` rather than PR target `pr_base`. `github_get_workflow_run_attempt`, `github_list_workflow_jobs` (up to 4 pages of 50 jobs per call, capping returned rows at 30 while preserving each job's real `attempt` and shared `sha`), and `github_get_workflow_job` (up to 40 steps with `first_failed_step`) inspect earlier attempts and job failures without downloading job logs.

`github_list_commits` lists up to 30 commits from a branch, tag or full SHA in Git history order, optionally filtered by a commit path and an absolute `since`/`until` window of at most seven days. GitHub filters `since`/`until` on the committer timestamp; `committed` and `authored` are commit metadata times, never push, merge or deployment times, and a row inside the window can follow one outside it. A branch or tag first pins its tip in one request, returns `tip_sha`, and uses that SHA for the list request; page 2+ requires the 40-character SHA as `git_ref` so a moved branch cannot change later pages. The result echoes `since`, `until`, `path` and `time_field: "commit"`, flags a full page with `more_pages`, and treats every commit in the range as a candidate, never a cause. `github_list_commit_pull_requests` returns up to ten pull requests associated with a commit SHA with `relation: "merge_commit"` for the PR's merge commit or `contained`, keeps fork PRs into this repository with `from_fork: true`, drops rows whose base repository differs and counts them in `other_repository`, and reports zero rows as no associated PR rather than guessing.

`github_list_check_annotations` returns up to 20 annotations for one numeric check-run or GitHub Actions job ID, failures first, with `level`, `path` (null when the path is secret), `start_line`, `end_line`, redacted `title` and `message`, a `redactions` count and coverage; a page of 50 flags `more_pages`. Redaction is best effort: it removes terminal escapes and control characters and masks GitHub tokens, `AKIA` cloud keys, `Authorization` values, `Bearer` tokens, PEM blocks, long hex/base64 runs, URL query strings and email addresses with `[redacted]`, and clips title at 200 and message at 500 characters after redaction. `raw_details`, output summaries and logs are never returned. Annotation text is untrusted data.

`github_list_commit_statuses` reads the older commit-status API for one 7–40 character commit SHA (never a branch), one page of 100 rows (page 1–5). It groups rows by `context`, returns at most 30 contexts with the newest `state`, `updated`, oldest `created` and up to three distinct overwritten `earlier_states`, counts contexts by newest state, and flags a full page with `more_pages`. It requires the optional **Commit statuses** permission. `github_list_checks` continues to cover check runs from GitHub Actions and third-party apps using its `app` field; the CI guide scans commits, checks and statuses, reconciles an Actions job with its check run by ID, and keeps status contexts with the same name separate.

`github_search_issues` searches issues in one repository through `/search/issues`. The plugin builds the entire query in `plugins/github/query.ts`: it always starts with `repo:<owner>/<repo> is:issue`, strips quotes and backslashes from text before wrapping it in double quotes, and quotes label and milestone values, so caller text and labels cannot add a qualifier outside quotes. Supports optional `in`, `state`, `author`, `assignee`, up to five exact `labels`, an exact `milestone`, and a `created`/`updated` window of at most 31 days. Up to 20 issues are returned per page with number, title, state, author, created, updated, closed, comment count, up to five labels and a redacted 300-character excerpt; rows with `pull_request` are dropped, the repository guarantee is the fixed `repo:` qualifier, and `coverage` reports `search_cap` above 1,000 matches, `incomplete` for `incomplete_results`, or `more_pages`/`row_cap`. `github_list_issue_comments` reads up to 20 comments per page for an issue or PR number with redacted excerpts capped at 500 characters. `github_list_labels` returns up to 100 labels per page (name and description), and `github_list_milestones` returns up to 30 milestones filtered by state (open, closed or all) with number, title, state, due date and open/closed issue counts; both verify names before using them as search filters.

`github_search_pull_requests` reuses the same `search_issues` operation and query builder with `is:pr` and a fixed `kind: "pr"` argument. It supports quoted text, base/head refs, state (open, closed, merged or all), author, review_requested, reviewed_by, labels and a created/updated/merged window up to 31 days, drops rows without `pull_request`, returns up to 20 PRs with merged_at, draft, labels and coverage, and distinguishes merged from closed-unmerged PRs. `github_list_pull_request_reviews` returns up to 30 reviews per page with GitHub's distinct states, submitted time, commit SHA and redacted excerpt. `github_list_review_threads` groups review comments by `in_reply_to_id` into at most 20 threads with path, line, commit, outdated, replies, last author/update, redacted excerpt and `resolved: "unknown"` (REST does not expose thread resolution). `github_get_pull_request` also returns `requested_reviewers`, `requested_teams`, `head_ref`, `mergeable` and `mergeable_state`; `mergeable` stays null until GitHub computes it.

`github_list_releases` reads up to 30 releases per page with id, tag, name, draft, prerelease, created, published and target; a full page flags more_pages. `target` is the branch or SHA GitHub stores, not a verified commit. `github_get_release` returns those fields plus redacted notes clipped at 1,000 characters and no assets or asset contents. `github_resolve_tag` reads `GET /commits/tags/<tag>` so annotated and lightweight tags resolve to the commit `sha` and `committed` time; tag names are one 100-character segment with no slash or `..`. Releases and tags need only the existing Contents permission.

`github_list_environments` returns up to 30 environment names only, with no protection rules, secrets or variables; GitHub's App permission table lists this endpoint under **Actions** read-only. `github_list_deployments` reads up to 30 deployments newest first (id, environment, sha, ref, created, updated), filtered by environment and/or commit SHA. It has no time filter: page back until rows are older than the incident and check `more_pages` or `row_cap`. `github_list_deployment_statuses` reads one page of deployment statuses and returns up to 20 newest first with state, created and environment. Deployment and deployment status reads need the optional **Deployments** read-only permission; without it those calls fail while releases, tags and all other GitHub tools keep working. The `investigate_deployment` specialist guide describes how to distinguish released, deployed, inactive, failed and pending states and how to check rollbacks with `github_compare_commits`.

Tool names, descriptions, input schemas, examples and the GitHub agent instructions are declared in [`plugins/github/tools.ts`](https://github.com/pmdroid/hoot/blob/main/plugins/github/tools.ts) with the `@pmdroid/hoot` SDK and built into the bundled tool manifest. Hoot no longer has built-in definitions or core prompt text for these tools. Every tool is read-only. The instructions tell the model to discover repositories first, pass a branch, tag or SHA as `git_ref`, page excerpts with `start_line`, report partial lists, and use a pull request's `head_sha` for checks. Models only see the tools and instructions in channels where GitHub is connected and approved. Before each call Hoot still validates the arguments against its own limits, rechecks the live channel scope and installation membership, and refuses secret files. No earlier result, including one from another server, authorizes a later call. Each tool calls one plugin handler with a stable ID:

| Tool | Handler |
| --- | --- |
| `github_list_repositories` | `repositories` |
| `github_search_code` | `search` |
| `github_read_file` | `contents` |
| `github_list_pull_requests` | `pulls` |
| `github_list_issues` | `issues` |
| `github_get_pull_request` | `pull` |
| `github_get_issue` | `issue` |
| `github_list_pull_request_files` | `files` |
| `github_list_checks` | `checks` |
| `github_list_workflows` | `workflows` |
| `github_list_workflow_runs` | `runs` |
| `github_get_workflow_run` | `run` |
| `github_get_workflow_run_attempt` | `attempt` |
| `github_list_workflow_jobs` | `jobs` |
| `github_get_workflow_job` | `job` |
| `github_list_commits` | `commits` |
| `github_list_commit_pull_requests` | `commit_pulls` |
| `github_list_commit_statuses` | `statuses` |
| `github_list_check_annotations` | `annotations` |
| `github_search_issues` | `search_issues` |
| `github_list_issue_comments` | `comments` |
| `github_list_labels` | `labels` |
| `github_list_milestones` | `milestones` |
| `github_search_pull_requests` | `search_issues` |
| `github_list_pull_request_reviews` | `reviews` |
| `github_list_review_threads` | `review_comments` |
| `github_list_releases` | `releases` |
| `github_get_release` | `release_tag` |
| `github_resolve_tag` | `tag_commit` |
| `github_list_environments` | `environments` |
| `github_list_deployments` | `deployments` |
| `github_list_deployment_statuses` | `deployment_statuses` |

## Line history questions

For “When did this line change?”, use the GitHub plugin's `change_history` skill. It starts from a full commit SHA, lists commits touching the path with `github_list_commits`, reads the line range at each commit and its first parent with `github_read_file`, and resolves the first differing commit to pull requests with `github_list_commit_pull_requests`. The result is “last changed in” a candidate commit, capped at 5 commits, not exact blame and not a root cause; path history does not follow renames. Exact blame is unavailable because GitHub's REST API exposes blame only through GraphQL and shared GitHub connections allow only GET reads. `github_read_file` refuses secret paths at every revision, including parents.

## CI history questions

For “Did CI fail in a repository on main in the last 24 hours?”, use the GitHub plugin's `investigate_ci` skill (guide at [`plugins/github/skills/investigate-ci.md`](https://github.com/pmdroid/hoot/blob/main/plugins/github/skills/investigate-ci.md)). It keeps the default `github` skill for frame-to-change tracing and lists the CI workflow tools separately.

What the plugin and host enforce:

* **Pinned commits:** check pages above page 1 require a 40-character commit SHA as `git_ref`, and workflow, attempt, job and check responses echo the resolved `sha`; commit IDs and job IDs are decimal strings, never URLs.
* **Coverage:** every time-window or history result carries one bounded row array, `partial`, and `coverage` (`scope`, `pages`, `seen`, `total`, `reason`). `partial` is true only when `reason` explains why the read is incomplete, and the host records partial results as such.
* **Fail-closed reads:** a failed request fails that tool call and does not turn into rows. Hoot asks GitHub for extra permissions only on the token exchange for the operation that needs them, so an installation missing **Actions** or **Commit statuses** fails only the affected tools while the rest keep working; the host stops the investigation rather than letting a failure look like an all-clear.
* **Time windows:** `github_list_workflow_runs` validates absolute UTC `start` and `end` and echoes `start`, `end` and `time_field: "created"`; its upstream query filters on `created`. Runs created before the window and re-run inside it are excluded.
* **Bounded evidence:** rows and steps are capped and ranked with failures first; no patches, raw logs or credentials enter tool output.

What depends on the model following the guide:

* Choosing `github_list_workflow_runs` for time questions instead of `github_list_checks`, and computing absolute timestamps from the current clock.
* Reading earlier attempts when `attempt > 1` even if the run is green, and listing jobs and the first failed step for a failed attempt.
* Wording the answer: leading with the verified result, naming the branch and interval and gaps, distinguishing zero runs from a completed clean search, counting failed runs, attempts and recovered retries separately, and never calling a partial or failed read “clean”.

The host does not rewrite model prose. If a model ignores a partial result and calls the day clean, Hoot still records the result as partial and the remaining wording is only model guidance.

## GitHub hosted MCP pilot

For the existing GitHub App connection only, selected read operations use the read-only hosted GitHub MCP endpoint at `https://api.githubcopilot.com/mcp/readonly`. Hoot still signs the App JWT only for `https://api.github.com/app/installations/{installation}/access_tokens`, then sends only the short-lived installation token to the MCP endpoint. The installation repository listing prerequisite still runs before each hosted read, and the exchange requests only read permissions. User OAuth connections and all retained operations keep using the REST API.

| Hoot operation | Hosted remote tool | Inputs | Notes |
| --- | --- | --- | --- |
| `pull` | `pull_request_read` | `method: "get"`, `owner`, `repo`, `pullNumber` | Missing `merge_commit_sha`, `mergeable` and team reviewers project as `null`/empty. |
| `files` | `pull_request_read` | `method: "get_files"`, `owner`, `repo`, `pullNumber`, `page`, `perPage` | Patches are discarded; only path, status and change counts are projected. |
| `reviews` | `pull_request_read` | `method: "get_reviews"`, `owner`, `repo`, `pullNumber`, `page`, `perPage` | Same review fields and redaction as REST. |
| `pulls` | `list_pull_requests` | `owner`, `repo`, `state`, `sort`, `direction`, `perPage`, `fields` | Requested fields are limited to the brief projection. |
| `issue` | `issue_read` | `method: "get"`, `owner`, `repo`, `issue_number` | Same numbers as pull requests; returned URL must match the approved repository. |
| `issues` | `list_issues` | `owner`, `repo`, `state`, `orderBy`, `direction`, `perPage`, `fields` | GraphQL cursor list; returns issues only. |
| `comments` | `issue_read` | `method: "get_comments"`, `owner`, `repo`, `issue_number`, `page`, `perPage` | Works for issue and pull request numbers. |
| `search` | `search_code` | `query` with fixed `repo:owner/repo`, `perPage`, `fields` | Cross-repository results are rejected. |
| `contents` | `get_file_contents` | `owner`, `repo`, `path`, `sha` | The requested ref (or the repository default branch) is first resolved to a commit SHA through the REST commit read. The returned resource URI must match the approved repository, path and SHA; binary, secret and private-key content is rejected. |
| `release_tag` | `get_release_by_tag` | `owner`, `repo`, `tag` | Returned release must match the approved repository and tag; `created_at` and `target_commitish` are absent from the current remote projection. |

Retained REST operations in the GitHub App path are installation discovery (`setup_installations`, `installations`, `user_repositories`, `repositories`, `setup_repositories`), commit and comparison reads including `commit`, `commits`, `compare` and `commit_pulls` (the remote commit tools omit parent SHAs and there is no comparison tool), issue and pull request search (`search_issues`; the remote issue search is semantic rather than the exact query builder), review threads (`review_comments`; cursor pagination does not map to page numbers), labels and milestones (paging and milestone state coverage differ), releases list (`releases`; missing created and target fields), tag resolution (`tag_commit`; no commit timestamp), and every CI and deployment operation (`checks`, `workflows`, `runs`, `run`, `attempt`, `jobs`, `job`, `statuses`, `annotations`, `environments`, `deployments`, `deployment_statuses`).

Capability inventory was captured from the read-only endpoint: MCP protocol negotiation advertises `2026-07-28`, `2025-11-25`, `2025-06-18`, `2025-03-26` and `2024-11-05`, and Hoot prefers `2026-07-28`; `tools/list` returned one complete page of 28 read-only tools with `readOnlyHint: true`, and `tools/call` responses contain JSON text plus `structuredContent`. The remote schemas mark `owner` and `repo` with `x-mcp-header` and require `Mcp-Param-*` request headers under `2026-07-28`. The merged broker/rmcp connection caches tool schemas only after a `tools/list` response on the same connection and Hoot opens a fresh connection per operation; until that shared SDK behavior is updated, a real `tools/call` for tools with `owner`/`repo` fails with a header mismatch. This is a shared SDK blocker documented for follow-up, not a provider-specific Rust change; REST remains the rollback path.

Rollout and rollback: keep the REST fallback available by switching the affected GitHub connection to user OAuth, or disable the hosted MCP operation declarations and approval entries in a reviewed bundle to return every operation to REST. No schema migration, provider-specific Rust code or React changes are required. Rotate the GitHub App key and revoke the installation token if a deployment is rolled back.

## Generated Apps screen

The GitHub card and setup screen are declared in [plugins/github/setup.ts](https://github.com/pmdroid/hoot/blob/main/plugins/github/setup.ts) and drawn by the shared Apps renderer. The screen asks for the GitHub App with its App ID, slug, owner and PEM file, or the App's user OAuth with an owner login. **Install on GitHub** starts the installation for the configured App; Hoot does not enumerate unrelated App registrations or change their permissions. After connecting, **List repositories** tests access and shows the first 30 repositories the saved connection can read, with a notice when there may be more. Saved keys, OAuth grants and channel approvals carry over without reconnecting, because the auth choices keep their existing ids.

An empty installation or a missing read permission fails the connection test. Check that the configured App is installed for the owner login, that it has repository access, and that the owner has approved any permission changes. With user OAuth, the connection can only see repositories shared by both the App installation and the authorizing user.
