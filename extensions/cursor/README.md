# Cursor Cloud Agents for Hoot

Install this plugin on a Hoot release with SDK argument paths. It uses [Cloud Agents API v1](https://docs.grok.com/build/agents-window/cloud-agent/api/endpoints) at `https://api.cursor.com`. Cursor's docs redirect to Grok Build. No local coding runtime is needed.

## Setup

1. Connect the intended GitHub repositories to the cloud agent account. Create a dedicated service account API key with the minimum required repository access. The credential controls which repositories and agents are visible to everyone in a shared channel.
2. In Hoot, under **Apps → Manage plugins → Install or update**, choose **Local archive** and upload [plugin.hoot](plugin.hoot). Review the API origin, routes and capabilities before approving.
3. Open the Cursor Cloud Agents card in Apps. Paste the API key, test it and save. The test lists models and starts no work.
4. Share the connection with the intended Slack channel. Read access allows listing repositories, models and recent agents and checking a run. Write access also allows launching, following up and cancelling. Keep confirmation enabled for billable operations.

## CI fixes

For an explicit handoff with a known repository, job and failing location, Hoot can propose a task directly. Cursor checks access on launch. The optional `repository` filter on `cursor_list_repositories` matches owner/repo case-insensitively across the returned response before applying the 100-row limit. Missing entries do not establish access denial.

## Slack examples

- “@Hoot use Cursor to add setup instructions to example/docs from main. Run the docs tests and open a PR.”
- “@Hoot check Cursor run run-… on agent bc-… and show me the PR.”
- “@Hoot ask Cursor agent bc-… to add troubleshooting steps too.”
- “@Hoot cancel Cursor run run-… on agent bc-….”

Use a single GitHub repository and a short prompt (up to 900 UTF-8 bytes). Omit the starting ref or model to use the provider defaults. New tasks use a new branch and request a PR. Hoot never merges it. Starting a task and following up can incur charges. Check recent agents before repeating an uncertain launch.

Status checks are on demand. The provider returns the agent’s current branch and PR snapshot even for old runs. An agent can have several runs. Use the exact run ID for results and cancellation. Cancelling a remote run leaves pushed changes intact.

## Rebuild locally

From the repository root with Bun 1.3.14 and Node installed, run `npm ci --prefix packages/sdk --ignore-scripts` followed by `extensions/cursor/build.sh`. CI rebuilds the archive with that Bun version and fails when the bytes differ from the committed file. The script runs the SDK CLI fixtures and rebuilds the archive using the local SDK. The tests use recorded example responses and need no API key.
