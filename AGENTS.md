# Installing Hoot with an agent

Use this runbook when the operator asks you to install Hoot on a host. It is not permission to create or install an app on an arbitrary Slack workspace.

1. Confirm the intended host, Slack workspace, empty dedicated PostgreSQL database, and HTTPS origin. For an existing installation, **never run init**. Keep its exact key and environment; use the upgrade procedure in [docs/installation.md](docs/installation.md).
2. Use the version-pinned release and verified checksum. Route HTTPS to the loopback listener on port 3000, or let Hoot terminate TLS using existing PEM files. Redact query strings for the temporary `/auth/slack/install/callback` at any proxy. Socket Mode needs no publicly reachable events endpoint.
3. Generate the manifest offline via `hoot init --manifest https://hoot.example.com` if the operator wants to inspect it first. No token is needed to export it.
4. The operator generates an App Configuration access token from https://api.slack.com/apps for the intended workspace and enters it directly into the local hidden prompt. Do not request the token in chat, print it, include it as a command-line argument, place it in Git, or retain it in logs or output. Do not persist the configuration token in Hoot.
5. Run `hoot init --team T123...` to constrain the install to an already known workspace ID (omit the flag if the operator will select the intended workspace on Slack). When the install URL appears, hand that browser step to the authorized workspace operator for consent. Never bypass Slack admin policies. Don't log the URL, which contains a single-use state.
6. After the wizard succeeds, source the private environment without printing it, run `hoot check`, and then start `hoot serve` in the operator-approved service manager. Verify HTTPS dashboard login as owner/admin, then complete the OpenRouter and approved test-channel checklist. Invite Hoot only into the authorized test channel and verify a synthetic mention in the original thread. Check native Working/Stop and image upload when supported.

## Agent-assisted setup without prompt scripting

A protected answers file can supply the infrastructure decisions and database URL rather than entering them interactively. Create it under a private directory with permissions 0600 as the install user. For example, its five lines can be:

```text
https://hoot.example.com
y
postgresql://hoot@localhost/hoot
y
y
```

These are, in order: HTTPS origin; whether an existing reverse proxy handles HTTPS (if no, insert two additional lines containing the certificate and key paths); the database URL; confirmation of fresh initialization; confirmation to create an app using the Manifest API. For a real database password, use the operator's local secret manager to prepare this file without exposing the contents. Do not commit the file.

With an answers file the wizard asks nothing about Tailscale. If the operator wants live previews on the machine's Tailscale name, follow [Previews over Tailscale](docs/sandbox.md#previews-over-tailscale) after setup. The operator runs the `tailscale serve` commands.

Run `hoot init --answers /secure/hoot-answers --team T123...` in the operator's local terminal. The temporary Slack configuration access token is read separately from standard input, either via a hidden terminal prompt or through a secure pipe from the secrets manager; it is not stored in the answers file. Slack installation still needs the operator's approval in the browser. This command is not a bypass for app approval policies.

If a configuration token is unavailable, use the manual path instead of trying to automate Slack's undocumented browser interfaces.

## Completion and recovery

Report the exact Hoot version, verified workspace and app IDs (never tokens), migration result, redacted check outcome, verified HTTPS sign-in and test-thread reply. Do not claim actual Slack installation or sign-in from mocks.

If there is a `hoot.env.slack-setup` marker, inspect Your Apps to reconcile the possibly created app, then use the manual path. If a private `hoot.env.pending` exists, preserve its key and use the recovery instructions in [docs/installation.md](docs/installation.md); never overwrite configuration or reinitialize that database. Never print any of the private environment files.
