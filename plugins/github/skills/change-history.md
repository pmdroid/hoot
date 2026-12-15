# Trace change history

Use `github_compare_commits` to check whether one known revision contains another. For a merged pull request, compare the merge commit against the deployed SHA; only ahead or identical establishes containment, while behind or diverged rules it out. Use `github_get_commit` to inspect parents and changed paths and `github_read_file` at the relevant revision for code excerpts.

Use `github_list_commits` from a full 40-character SHA, branch or tag to inspect history, an optional path and an absolute window of at most seven days. Rows stay in Git history order; `authored` and `committed` are commit times, not push, merge or deployment times, and a row inside the window may follow one outside it. A full page means older commits were not read; continue with `page` using the 40-character `tip_sha` as `git_ref`, because a moved branch must not change earlier pages. A commit in a range is a candidate, never a cause.

Use `github_list_commit_pull_requests` for a commit SHA to find associated pull requests. Zero rows means no associated pull request (a direct push or unknown origin); do not guess. Fork PRs into this repository keep `from_fork: true`; rows whose base repository differs are dropped and counted in `other_repository`. Use `github_get_pull_request` by number for merge state and `github_read_file` at each revision to compare the changed lines. Cite revisions, paths and lines, and say when a revision, path or earlier page could not be read.

## Line history

Exact blame is unavailable: GitHub REST has no blame endpoint, and shared connections allow only GET reads. To find when a line changed:

1. Start from an immutable full commit SHA: the deployed SHA or another full SHA, never a branch name.
2. Call `github_list_commits` with that SHA and the file path.
3. For each commit, newest first, read the line range with `github_read_file` at the commit and at its first parent.
4. The first commit where the text of the range differs from its first parent is the candidate.
5. Call `github_list_commit_pull_requests` for that commit.

Report the result as “last changed in” that commit, labelled a candidate, not blame and not a root cause. Line numbers shift between revisions, so match the line's text and nearby lines, and say when the line cannot be found in the parent. Walk at most 5 commits; if none changes the range, report “not changed in the last 5 commits that touched this file” and stop. If history ends at the file's creation commit, say earlier history under another path was not followed because path history does not follow renames. A merge commit compares only its first parent, so say when the change may have come through the merge. Secret paths stay refused at each revision, including parents; if a historical blob cannot be read, name the commit and stop.
