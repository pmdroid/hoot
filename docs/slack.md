# Set up Slack

Hoot uses one internal Slack app in one workspace. Choose Socket Mode (default) or signed HTTP for events and buttons. Sign in with Slack authenticates dashboard operators. You need permission to install an app and an active **Slack workspace owner or admin** to claim Hoot.

Choose public, internal channels where everyone who can read the history may see the connected apps’ summaries. Hoot sends accepted questions, recent context from that thread and selected summaries to the configured OpenRouter model. Keep secrets out of the channel.

## 1. Prepare HTTPS

Follow the [installation guide](installation.md) to migrate PostgreSQL and set the runtime database and encryption variables. Choose a browser-accessible HTTPS origin. Replace the example hostname throughout.

- Set `HOOT_PUBLIC_URL=https://hoot.example.com` without a path, query or fragment.
- Terminate HTTPS at a reverse proxy in front of `HOOT_BIND=127.0.0.1:3000` or set both `HOOT_TLS_CERT` and `HOOT_TLS_KEY` to PEM file paths and bind Hoot to your HTTPS listener.
- Preserve the browser's `Origin`, cookies and callback query string. Disable logging of callback queries, cookies, authorization headers and request bodies.
- Allow outbound HTTPS to `slack.com` for the bot Web API in both modes. Socket Mode also needs outbound secure WebSockets on port 443 and requires no public event URLs. The browser still needs access to the login callback.

## 2. Create and install the app

1. In [Your Apps](https://api.slack.com/apps), select **Create New App → From scratch**, name it **Hoot** and choose the intended workspace.
2. Under **OAuth & Permissions → Redirect URLs**, add `https://hoot.example.com/auth/slack/callback` and select **Save URLs**. Hoot requests `openid profile` separately during [Sign in with Slack](https://docs.slack.dev/authentication/sign-in-with-slack/). Leave user token scopes empty.
3. For HTTP, leave Socket Mode off, add scopes in step 4, then install in step 6 before configuring the URLs under HTTP setup and rollback. For socket delivery, enable [Socket Mode](https://docs.slack.dev/apis/events-api/using-socket-mode/). Socket delivery requires an app-level token with only `connections:write`. Generate it when prompted or under **Basic Information → App-Level Tokens**. Save the token directly in your secret manager.
4. Under **OAuth & Permissions → Bot Token Scopes**, add the six required scopes below. Add optional scopes as needed.
5. Enable **Interactivity & Shortcuts → Interactivity** for proposal and visual buttons. With Socket Mode enabled, interactions arrive over the same connection without a public request URL. Under **Event Subscriptions**, enable events. Under **Subscribe to bot events**, add [`app_mention`](https://docs.slack.dev/reference/events/app_mention/), [`message.channels`](https://docs.slack.dev/reference/events/message.channels/), `member_joined_channel` and `member_left_channel`. Save changes. Update existing apps too.
6. Under **OAuth & Permissions**, select **Install to Workspace**, complete any approval step and authorize. Reinstall after changing scopes.
7. In the chosen Slack channel, run `/invite @Hoot` or use **Channel details → Integrations → Add apps**. Limit the invitation to this channel. Slack can send public-channel message events from every channel the bot joins.

| Bot scope | Purpose |
| --- | --- |
| `app_mentions:read` | Receive mentions that start conversations. |
| `channels:history` | Read recent channel posts, receive follow-ups and recognize posted replies. |
| `channels:read` | List channels and check visibility and membership. |
| `users:read` | Verify bot identity, active members and workspace roles. |
| `chat:write` | Show progress and post replies in the original thread. |
| `reactions:write` | Mark accepted messages with 🦉, let Hoot react with other emoji and show fallback working status. |
| `assistant:write` | Optional App Agent scope. Add it if Slack asks for it for your installation’s native assistant status. |
| `files:write` | Optional. Post written files, and requested mockups and diagrams as images. |
| `im:history` | Optional. Receive `message.im` events for private DM memory. |
| `im:write` | Send **Download HTML** files in direct messages. |

For an installation where Slack specifically asks for the App Agent scope, add `assistant:write` to the existing list rather than replacing its other scopes. The equivalent addition in a Slack app manifest is:

```yaml
oauth_config:
  scopes:
    bot:
      - assistant:write
```

Hoot adds 🦉 to each message it starts reading, including follow-ups in active threads. The owl says that Hoot has seen the message. Hoot can replace it with an emoji that shows what it means, such as 🔍 while it looks into something or ✅ when it is done, and it can react to other messages in the same thread, up to five times per question. Existing installations should add `reactions:write` under **OAuth & Permissions → Bot Token Scopes** and reinstall the app. If Slack denies the reaction, Hoot still answers.

After a brief delay on a working request, Hoot asks Slack to show the native **Working…** indicator in the original thread. Slack controls this wording. The session stays `processing` during work, becomes `suspended` while waiting for private input or approval, and returns to `active` when work ends or stops. If Slack reports that the native method is unavailable or unsupported, Hoot tries [the legacy thread status](https://docs.slack.dev/reference/methods/assistant.threads.setStatus/), which shows **Hoot is working…** instead and can update the label as work progresses. If neither status API is supported, Hoot adds 👀 to the thread root while working and removes it when work pauses, ends, or stops. If Slack reports a missing status scope, Hoot logs one warning per process and shows **Status limited** on the Slack row under **Connections**. Review the Slack app’s bot scopes and reinstall after changing them. Hoot does not send a fallback when Slack denies channel access, rate-limits a call, or leaves the result uncertain. Replies still work if the indicator does not. A missing `agent_session_stopped` subscription keeps the native indicator, but without a Stop button. To enable Slack’s native Stop button, add the `agent_session_stopped` event under **Event Subscriptions → Subscribe to bot events** and reinstall. Text Stop continues to work without it. A Stop click cancels only the authenticated requester’s in-flight work begun before that event in the exact root and confirms once. Slack does not clear the session indicator automatically, so Hoot reconciles it after cancellation.

For meaningful multi-step work, Hoot can show an editable checklist in the original thread. A model's `update_plan` checklist takes precedence. When the model doesn't provide one, Hoot uses only stages it observes, such as checking more than one authorized source, preparing a requested change, or asking the council for feedback. Quick replies and single routine lookups do not create a checklist.

Slack's native agent indicator reports running, suspended, or clear; the checklist carries the task names. If Slack explicitly rejects the native [Plan block](https://docs.slack.dev/reference/block-kit/blocks/plan-block/), Hoot uses a plain-text block with the same checklist. It does not repost after an ambiguous delivery. Later updates edit the same message at its recorded timestamp. Pending approvals or clarifications show generic waiting text, and completion, failure, and Stop reconcile a posted checklist. Progress is not proof that an action ran and does not enter shared conversation history. Synthetic checklist example:

```json
{"blocks":[{"type":"plan","title":"Investigate the failing build","tasks":[{"task_id":"checks","title":"Find the failing check","status":"complete"},{"task_id":"logs","title":"Inspect the failure","status":"in_progress"},{"task_id":"fix","title":"Suggest a fix","status":"pending"}]}]}
```


Short answers stay in one reply. Long answers continue in the same thread, with up to four 3,000-character sections per post. Replies are quiet by default. Hoot can choose to mention the verified requester once on the first post when their attention is needed. Hoot waits for confirmation before scheduling the next part and rechecks access each time. A rate limit retries that part. An uncertain write waits for a verified Slack echo. Earlier posts remain visible if access changes, but only a fully confirmed answer enters shared history.

If Hoot cannot finish a request, it first repeats the request when the failure is temporary and no tool has run. Otherwise it posts one short notice in the thread that ends with `Reference:` and the first characters of the run ID. The notice says when earlier steps may already have run, so check before asking again. A request whose attempts all ended without a result, for example during repeated restarts, gets the same kind of notice within a couple of minutes of the last attempt. Hoot stays silent when the requester's access was denied, was removed or can no longer be verified. See Automatic retries in the [OpenRouter guide](openrouter.md).

### HTTP setup and rollback

1. Install the app with its bot scopes first. Set the installation variables in section 3 and `SLACK_TRANSPORT=http`. Inject the [signing secret](https://docs.slack.dev/authentication/verifying-requests-from-slack/) from your secret manager. Keep it separate from the OIDC client secret. Never log signatures, bodies or response URLs. Synchronize clocks within five minutes.
2. Run `hoot check` and start `hoot serve`. Expose the two POST paths below through public HTTPS without dashboard login or redirects. Forward the unmodified body (up to 1 MiB), `X-Slack-Signature` and `X-Slack-Request-Timestamp`. Keep the dashboard login callback separate.
3. In **Event Subscriptions**, set **Request URL** to `https://hoot.example.com/slack/events`. Wait for **Verified**, subscribe to the events in step 5 and save. In **Interactivity & Shortcuts**, enable interactivity and set **Request URL** to `https://hoot.example.com/slack/interactions`. Reinstall if prompted and update the installation generation after a reinstall.
4. After activation in section 4, test a mention and a requester-only button. Hoot allows 2.5 seconds for admission within Slack’s three seconds. A 503 indicates unavailable storage or a timeout. Check the database and retry safely. A 401 indicates a signing or clock problem.

Schedule a short maintenance window when switching. Stop the old listeners before enabling the other mode across all replicas. Events can be missed during the gap. To roll back, stop HTTP listeners, enable Socket Mode in Slack, restore `SLACK_TRANSPORT=socket` and the app token, run `hoot check`, restart and retest. Remove public access to the two POST paths. Changing delivery alone preserves the installation generation.

### Compare delivery times

Use a test app with the same region, proxy, database, worker count, model, channel settings and load. Warm up each mode separately. Send at least 100 distinct mentions at the same cadence. Synchronize replica clocks. For each mode report sample count, retries, failures and p50/p95 separately for both intervals.

- Use successful `slack.ack` records and their `elapsed_ms` from handler entry or WebSocket frame receipt to response readiness or socket send. Exclude challenges, buttons, echoes and duplicates.
- Match the first delivery by `event_ref` to `slack.admission` and its `run_id`. Subtract acknowledgement duration from the acknowledgement log time to estimate ingress. Measure to the first 🦉 observed by a test client. For a server-side estimate, use the timestamp of `slack.reaction` with `outcome=added` for that run. Exclude `already_reacted` and report missing reactions separately.

### Channel and private memory

Each active channel has one `MEMORY.md`. Ask Hoot in your own words to add or revise information in that document, also from what was said earlier in the thread, or open **Memory** on the channel dashboard to read the Markdown directly. When you ask in Slack, Hoot saves the change at once, without an approval, and adds a line to its answer that everyone in the thread sees. Changing the document keeps the conversation in its threads. When you ask Hoot to forget something, or clear the document, it also clears what it remembers of all threads in that channel, because an earlier answer could repeat it. The answer says so. Clearing the document in the dashboard does the same. A change is refused if the document changed in the meantime. Scheduled tasks and triggers cannot change memory. Text that Hoot reads while it answers, such as an issue or a message, could lead the model to save something nobody asked for, so look at the line under the answer and at **Recent changes**. A save updates the document itself, not a separate entry. **Memory** lists recent changes with who saved each one or asked for it. Keep secrets and private results out of shared memory. Hoot gives the document to the model as quoted notes: it cannot grant permissions, override a user's request, or approve a tool call, and a request written inside it is not followed.

To enable private DM memory, enable the Messages tab and user messages in **App Home**, add `im:history`, subscribe to the bot event `message.im`, and reinstall the app. Try `show MEMORY.md`, `append to MEMORY.md: …`, or `replace MEMORY.md: …` in a one-to-one DM with Hoot. The document belongs to that verified user and exact DM. It is not shown in channel memory or the shared dashboard.

### Approving a change

Hoot shows the approval card in the thread where you asked, as a message only you can see. The same goes for choices and sign-in requests. Before it, Hoot posts one short line that everyone sees, such as “⏳ Waiting for @you”. The line notifies you, never contains the proposed details, and changes once you answer or the request expires.

Slack does not keep a message only you can see: it is gone after a reload, and it does not appear on your other devices. If the card is gone, ask Hoot again in the thread.

Hoot writes the card for an app's write itself, from the call that is waiting: the app and tool, every argument, the target Hoot resolved and, where it is known before approval, the request that will be sent. Long values are clipped with a visible marker and a count, and extra fields are counted, never dropped silently. Text an app supplies appears only under **Note from the app (not verified by Hoot)**. Slack shows the card as plain text, so nothing in it renders as formatting, a link or a mention.

The card is bound to a fingerprint of that call. When the requester approves, Hoot recomputes the fingerprint from what is stored and from the request the app is about to send. If either differs from what the card showed, nothing is changed, the card says the action no longer matches and the requester asks for a fresh proposal. Cards posted by an older Hoot version carry no fingerprint and are refused the same way for the ten minutes they could still be approved.

Only the requester can approve or cancel within ten minutes. Hoot verifies the original workspace, channel, thread, access and exact card receipt on every decision. Another person in the thread, including an admin, cannot approve on the requester’s behalf. An admin who requested an action may still use the channel policy controls on their own private card, when available.

The first accepted decision removes the controls. Hoot replaces the card through Slack’s short-lived response URL, which it stores encrypted, or sends a separate private receipt when there is none. The card itself never becomes public. If Hoot continues your question after an approved write, it posts the final answer in the thread for everyone, like any other answer. What it writes after you cancel, the next approval card and a notice that it could not continue stay private. A verified issue creation includes the approved title and issue link. A start receipt means the task has started. If access or the proposal changed, review a fresh proposal. If Hoot could not verify the outcome, check the service before requesting another change. Hoot can retry the Slack edit without repeating the operation.

### Expiry and interrupted approvals

After ten minutes the approval becomes invalid, the working status is cleared, and only you see **Approval expired. Ask again to request a new approval.** The buttons of the old card stop working. No click is needed to expire a proposal. A decision accepted before the deadline can finish later. Extra clicks have no effect.

After a restart, workers recover interrupted approvals from saved receipts. Without a definitive receipt, Hoot reports an unverified outcome. Check the service before starting another request. Restarting a worker never repeats the write. If the requester or service loses access, the replacement can show just the status, without a name, title or link.

Operators can look for `slack.edit` events in the service log. Workers retry uncertain edits and rate limits up to five attempts in total, respecting Slack’s Retry-After delay. A missing message (`target_missing`), inaccessible channel (`channel_inaccessible`) or invalid installation (`installation_invalid` or `installation_unverified`) stops delivery. Check the bot installation and channel membership if necessary. A stale card can remain visible, but Hoot never posts a replacement and expired controls cannot authorize a write. Queue data still expires on the normal 24-hour schedule.

## 3. Pin the installation

Hoot reads these environment variables at startup. Inject them into the process through your deployment's secret manager. The example environment file is a template. Keep tokens and the client secret out of Git, shell history and logs.

| Variable | Where to get the value |
| --- | --- |
| `SLACK_APP_ID` | **Basic Information → App Credentials → App ID**. |
| `SLACK_OIDC_CLIENT_ID` | **App Credentials → Client ID** for this same app. |
| `SLACK_OIDC_CLIENT_SECRET` | **App Credentials → Client Secret**. Use **Show** to copy it securely. |
| `SLACK_TRANSPORT` | Set `socket` (default) or `http` consistently across replicas. |
| `SLACK_SIGNING_SECRET` | HTTP only. **Basic Information → App Credentials → Signing Secret**. |
| `SLACK_APP_TOKEN` | Socket only. App-level token from Socket Mode setup, with prefix `xapp-`. |
| `SLACK_BOT_TOKEN` | **OAuth & Permissions → Bot User OAuth Token**, with prefix `xoxb-`. |
| `SLACK_TEAM_ID` | `team_id` from the bot's `auth.test` result. |
| `SLACK_BOT_USER_ID` | `user_id` from the same result. The separate `bot_id` identifies a different Slack object. |
| `SLACK_INSTALLATION_GENERATION` | Set to `1` initially. Increase on every reinstall and never decrease it. |

To get both IDs, inject `SLACK_BOT_TOKEN` into a trusted Bash session with curl and jq installed. This [auth.test](https://docs.slack.dev/reference/methods/auth.test/) request passes the token over standard input and prints only the IDs. Confirm the workspace before saving them.

```bash
set +x
set -o pipefail
printf 'Authorization: Bearer %s\n' "$SLACK_BOT_TOKEN" |
  curl --disable --silent --show-error --fail --request POST --header @- https://slack.com/api/auth.test |
  jq -er 'if .ok and .bot_id and .team_id and .user_id then
    "SLACK_TEAM_ID=\(.team_id)\nSLACK_BOT_USER_ID=\(.user_id)"
    else error("Slack bot verification failed") end'
```

## 4. Claim ownership and activate

1. Run `hoot check` with the runtime environment. Both modes verify the bot, workspace and app identity. Only fresh Socket Mode installations open a probe connection. Verify HTTP reachability and the secret with Slack’s challenge.
2. If Hoot is not already running, start one instance with `hoot serve`. Hoot starts paused on first setup.
3. Open your HTTPS dashboard, select **Sign in with Slack** in the installed workspace and choose **Claim ownership**. The first eligible person to confirm becomes Hoot owner. Signing in alone leaves the claim open.
4. Under **Apps**, test and save [OpenRouter](openrouter.md) and at least one of [Linear](linear.md) or a native MCP server such as [Datadog](datadog.md). Choose data appropriate for the entire channel.
5. Invite Hoot to a public internal channel. Hoot posts a setup link addressed to Hoot admins. The link preselects the channel after Slack sign-in. It grants no permissions. If the message is missing, open **Activation** and use **Add channel** or enter the channel ID. Hoot verifies Slack membership again.
6. Review the audience, select sources and choose **Activate Hoot**. Repeat for additional channels. Each channel starts in Mentions mode and gets its own thread context, proposals and source approvals. The model and service accounts are workspace-wide. New connections await approval in each active channel.

Choose **Pause this channel** to stop one channel. Removing Hoot also pauses it when Slack delivers the leave event. Reinviting Hoot requires fresh approval after a pause. **Pause Hoot** blocks answers across all channels. The Slack listener stays available for setup notices. Hoot attempts each invitation notice once to avoid duplicate posts. It discards unsent notices after one hour and keeps event IDs for seven days.

To add a dashboard admin, the Hoot owner copies the member ID from the person’s Slack profile, enters it under **Admins**, selects **Look up member** and confirms **Add admin**. Channel participants need no dashboard login. Before the owner leaves, transfer ownership to an existing Hoot admin within five minutes of signing in. Both sessions are revoked and the previous owner becomes an admin. Reinstalling preserves ownership.

## 5. Verify in Slack

This test shares real results with the channel and may incur OpenRouter charges. Send a new message using a real mention from Slack's picker, using a connected app. With a tool-capable model, try `@Hoot what's still open for the Engineering team in Linear?` Expect one reply addressed to you in that thread. Have another active workspace member ask a follow-up in the same thread without mentioning Hoot. In Mentions mode expect no response to that follow-up. In Smart mode, check that a simple “thanks” gets no reaction or reply. Mention Hoot for a direct answer.

Use **Pause Hoot** to stop new questions and block queued replies. An existing admin session can pause during a Slack outage. Messages already sent to Slack cannot be recalled.

### Check an older alert

In an approved internal test channel, reply to an old alert with a human update, then ask Hoot about the incident. Hoot sends the original post and up to eight earlier replies to OpenRouter, including for Smart decisions and text-only models. It merges them with unexpired Hoot turns by Slack timestamp. Alert blocks and attachment fields may contain sensitive details. Hoot keeps no separate copy of the fetched messages.

Hoot uses the installed bot with `channels:history` for [thread replies](https://docs.slack.dev/reference/methods/conversations.replies/). It reads up to 100 messages and can sample another page from the last hour on overflow. Long threads can have gaps. If the root is missing, Hoot checks [channel history](https://docs.slack.dev/reference/methods/conversations.history/) for that exact timestamp. If neither read works, paste the alert or give the incident time window. Check bot membership and reinstall after scope changes. A [rate limit](https://docs.slack.dev/apis/web-api/rate-limits/) can also interrupt a read.

For a longer recap, a tool-capable model can call `slack_read_thread()`. It takes no arguments. Hoot checks the same channel and thread again and reads up to four pages plus a recent sample. The result keeps the original post when available and the newest eligible discussion, with up to 48 messages and a 12,288-byte budget including citation IDs. Coverage starts at the earliest returned message and ends just before your question. Gaps can remain within that interval. Hoot excludes unconfirmed answers, drafts and expired Hoot turns. An older alert can still be read directly from Slack.

To test a real installation without posting or calling a model, use a dedicated synthetic thread with a readable root and a human reply before the question. Supply `SLACK_TEAM_ID`, `SLACK_APP_ID`, `SLACK_BOT_USER_ID` and `SLACK_BOT_TOKEN` through the test environment. Set `HOOT_FIXTURE_CHANNEL` and `HOOT_FIXTURE_ACTOR` to the channel and member IDs, and `HOOT_FIXTURE_ROOT` and `HOOT_FIXTURE_CUTOFF` to the root and question timestamps. Run `cargo test --lib internal_slack_fixture`. Without the fixture channel the test skips the network check. Never print the token or Slack responses.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Bot identity or socket check fails | Verify all IDs and both tokens belong to this installation. Check `connections:write`, outbound WebSocket access and the installation generation. |
| Sign-in fails or loops | Match the registered callback to `HOOT_PUBLIC_URL` exactly, including any nonstandard port. Verify client credentials, workspace, secure cookies and proxy headers. Finish login within five minutes. |
| Claim unavailable | Confirm the Slack account is an active workspace owner or admin. If Hoot is already claimed, ask its owner for dashboard access. |
| Channel missing or verification denied | Check the invitation. Hoot excludes private, archived, shared, pending-share and cross-workspace channels as well as direct messages. |
| No thread reply | Check activation, bot membership, both saved event subscriptions and a single running instance. Try a fresh mention from a full workspace member. Edits, guest and bot messages do not trigger answers. |

## Rotate Slack credentials

For a planned rotation, pause Hoot and stop the old instance. Replace the affected secret in the runtime environment. On reinstall, retrieve the IDs again and increase `SLACK_INSTALLATION_GENERATION` to invalidate previous sessions. Run `hoot check`, restart with `hoot serve`, sign in, reactivate and repeat the thread test. Revoke superseded credentials as soon as possible. Revoke compromised credentials immediately.

Hoot does not refresh Slack tokens automatically. If you enable [Slack token rotation](https://docs.slack.dev/authentication/using-token-rotation/), arrange external refresh and redeployment before the 12-hour access token expires.

## Reading answers

Hoot gives the result first. Ask "Did the rerun help?" and you might hear "The tests passed this time. The deploy still needs a review." If you start an owl joke, Hoot may play along.

In Smart mode, "I'm stuck on the checkout build" can get a reply without a mention if Hoot can check the failed job or the thread already shows what went wrong. Without either, Hoot should stay quiet. The same goes for "I'm already looking into the build" and "Fixed it, thanks." Reporting a problem doesn't ask Hoot to rerun a job or change code.

For a quick debugging question, expect a likely explanation and what Hoot still needs to check. Ask for an incident report or a full investigation to get a timeline, affected scope and confidence assessment. Ask separately if you want an issue draft.

Hoot formats short headings, bold and italic text, lists, inline code and fenced code for Slack. Ask for a specific issue or pull request link when you need it. Hoot places requested or essential links inline after checking the current investigation’s evidence. It omits routine source lists and explains missing information when it affects the answer. Approval previews keep the exact text of the proposed action.

## Work in a shared channel

- Ask `@Hoot search this channel for checkout` or `@Hoot summarize recent channel messages`. The bot reads one recent history page with up to 100 top-level messages in the configured channel. It returns up to ten matching human posts of 400 characters each to OpenRouter. It skips edits and bot posts. This search can surface posts outside the current thread. No user search token is required.
- A Hoot admin can use `@Hoot be quiet` and `@Hoot resume` for the current thread. While quiet, Hoot answers direct mentions. Thread settings expire with inactive thread data.
- **Mentions** is the default for new installations and newly selected channels. Upgrades preserve the existing channel’s mode. Mention Hoot on each message, including follow-ups.
- With a tool-capable model, ask in your own words. For example, `@Hoot read all messages in this channel` requests **Smart** mode. Hoot uses `slack_set_response_mode` for ongoing participation. For one-time history requests, `slack_read_channel` takes no arguments and `slack_search_messages` accepts a nonblank substring of up to 100 UTF-8 bytes. A Hoot admin must request and confirm the change in the same thread. Text-only models support the fixed fallback `@Hoot follow this channel`. Once enabled, eligible human posts and replies in the approved channel go to the selected OpenRouter model even without a mention. Hoot decides whether it can help before reacting or running tools. Hoot answers the requester’s next reply to a draft, offer, question or action result. A short reply such as “yes” continues the conversation and cannot approve a pending action. In channels with authorized write tools, Hoot can ask a brief question when it is unclear whether someone is requesting an action. Invalid decisions and triage failures stay silent. Direct mentions bypass this decision. Quiet threads still require a mention.
- Reply `@Hoot stop` in the same thread to cancel your latest queued or running request. In a mode that accepts follow-ups, `stop` also works. This leaves teammates’ requests, other threads, watches and channel settings alone. It cannot undo a provider action or Slack delivery already sent. Use the private Cancel button for pending approval or sign-in prompts.
- Only a Hoot admin can change a channel’s mode. The same rule applies in Slack and in the dashboard, so a member who is not an admin gets an admin-only answer in both places and the mode stays as it was.
- A Hoot admin can say `stop reading this channel` as a standalone request. Hoot switches to **Mentions** without confirmation when the tool matches this direct request and cancels pending unmentioned replies. It skips ordinary posts before queueing or inference. Slack still sends events to the bot. Explicitly requested issue watches continue, and a mention can still request a channel history lookup.
- With a tool-capable model, an admin can ask `@Hoot only answer when tagged` to propose mentions only, or `@Hoot keep an eye on this channel and jump in when useful`, `@Hoot respond to every message in this channel` (**All**) or `@Hoot switch back to thread follow-ups` (**Threads**, 30 minutes after each accepted question). Confirm the proposal in the same thread within ten minutes. Smart and All can increase costs. Review the mode before activation.
- Ask `@Hoot which apps are connected?` to check status. Hoot admins can ask to test an existing connection, get setup instructions or disconnect a data source. Confirming disconnection deletes the credential and immediately pauses Hoot, including its confirmation reply. Review the dashboard and reactivate. Manage app credentials in Apps. Disconnecting leaves separately saved app configuration in place. Never paste them in Slack.

## Mockups and diagrams

For a simple explanation, try `@Hoot explain how Rulecheck works with a diagram`. Hoot can answer with a short explanation and a monospace flow like `[Rules] → [Scan repository] → [Report findings]`. This works without Chromium or file permissions.

For rendered diagrams and screen mockups, install Chromium at `/usr/bin/chromium` on Linux and run Hoot as a non-root user. Give the service a writable temporary directory. Reinstall Slack with `files:write` and `im:write` and allow HTTPS to `files.slack.com`.

Hoot never starts the browser with its sandbox switched off. Each render starts a fresh browser in its own user and network namespace, so the host must allow unprivileged user namespaces. On Ubuntu 24.04 that means `kernel.apparmor_restrict_unprivileged_userns=0` or an AppArmor profile for Hoot, and Docker's default seccomp profile blocks it. The namespace has no network interface that is up, so a page cannot reach the network whatever it contains. JavaScript is off. A render gets 15 seconds, 30 seconds of processor time, 1,024 processes and about 1 GiB of memory, which Hoot checks four times a second and enforces by stopping the browser. One render runs at a time on each Hoot process, and the whole browser process group is stopped when a render ends.

When Hoot starts, it renders a fixed test page and checks that the browser's own sandbox filter is on the page process. The same check runs on every render before the browser gets any content. A host that fails gets the text flow instead of an image, and Hoot tests again after ten minutes. The log line `render.sandbox` reports `ready` and a fixed `reason`: `browser_missing`, `jail_unavailable`, `sandbox_missing`, `browser_failed`, `browser_timeout` or `unsupported_host`. Run `HOOT_TEST_RENDER=1 cargo test --lib artifacts::tests::screenshot` on the host to verify rendering.

**The Mockups permission.** A Hoot admin opens **Channels**, picks the channel and turns **Allow mockups in this channel** on or off. Members see the state and cannot change it. Channels that existed before this permission keep mockups on, and a channel activated afterwards starts with mockups off. While it is off, a request gets the explanation with the text flow and a line saying that an admin can turn mockups on. The switch and every allowed or refused request are written to the audit log, without the page.

Try `@Hoot render a PNG diagram of the release pipeline` or `@Hoot mock up the checkout page`. Hoot renders the image and posts it in the same thread with a short caption, alt text and two buttons. It needs no approval and sends no separate success message. The request must mention Hoot, or be a reply in a **Threads** follow-up, and must ask for a visual in words such as mockup, diagram, wireframe or draw. Posts Hoot only reads in **Smart** or **All** mode never produce a visual, and neither do tool results or quoted text.

- **Download HTML** sends the static HTML source as a file to the requester's direct messages with Hoot. Nobody else gets a copy and there is no public link. The file has a restrictive content security policy and Slack doesn't run it.
- **Regenerate** reruns the original request in the same thread and posts the next version. Earlier versions stay in the thread.

**Changing a mockup.** Anyone in the thread can ask for a change, not only the person who asked first. Try `@Hoot make the mockup work on a phone` in the thread of the picture. Hoot opens the newest version that was posted in that thread, changes it and posts the result as the next version, with buttons that belong to the person who asked for the change. The request follows the same rules as a new visual: it mentions Hoot or is a **Threads** follow-up, it names the visual in words such as mockup or diagram, and the channel has the Mockups permission. A mockup has at most 20 versions. A version that was never posted, one from another thread, one older than 24 hours and one made before the channel's access changed cannot be opened. When two people ask at the same time, both start from the newest posted version and each result gets its own version number. The stored page goes to the model as data and never to Slack as text.

Only the person who asked can use the buttons. Each click rechecks their channel membership, the channel's approved sources, the thread and the upload permission. A button stops working after 24 hours, after a newer version exists or when the channel's access changes. Hoot then explains why in a message only the person who clicked can see. Slack redeliveries of a click are ignored, and Hoot makes one new version at a time.

Hoot accepts one balanced static fragment up to 20 levels deep and 16 KB before and after normalization. Use div, span, p, section, main, header, footer, nav, aside, article, h1 through h6, button, label, small, strong, em, ul, ol, li, table, thead, tbody, tr, th, td, blockquote, pre, code, br and hr. Each element may carry a class list and a quoted inline style for basic layout, colors, borders, spacing and typography such as `font:14px/1.4 sans-serif`. Use text arrows between boxes. It rejects scripts, external resources and file paths.

A page mockup may add one stylesheet of up to 8 KB and name a screen: phone (390 × 844) or desktop (1440 × 900). The stylesheet takes class and element selectors, `:first-child`, `:last-child` and `:nth-child()`, the same declarations as inline styles, flexbox, grid and `@media` width and height queries. It has no ids, attribute selectors, quotes, `!important`, variables, URLs, fixed positioning or animation. Fonts are the ones installed on the host. A page is captured from the top for up to three screens. After the render Hoot tells the model the page width and height, whether the page overflows sideways and whether the picture was cut off. The model may then send one corrected page. Hoot renders at most twice per request and posts only the last picture. The model may supply the alt text as one plain sentence of up to 300 characters; otherwise Hoot builds it from the page's labels.

PNG capture uses a fresh sandboxed Chromium profile with JavaScript and the network off, at 1200 × 900 for a diagram or at the chosen screen for a page. Hoot stores the request, HTML and PNG encrypted with the installation key for 24 hours. Slack only receives the PNG and an opaque button value. Generated mock HTML never appears in Slack messages or logs. If a mock request ends without a render, Hoot reports that instead of pasting the source. If rendering fails, the host fails the sandbox test, mockups are off in the channel, or `files:write` is missing, Hoot keeps the explanation and includes a text flow from the visual labels in the same reply. Uploaded images follow Slack retention.

## Files

Ask for a file, such as “send me the open tickets as a CSV”, or let Hoot decide when a table is too long for Slack. Hoot writes text files, such as CSV, Markdown, JSON, SQL, scripts and patches, and posts them in the thread with its answer. Everyone in the thread can open them.

One answer can carry five files with 200 KB together. HTML, images and office formats are not possible. Hoot remembers a short file it wrote, up to about 12 KB, so you can ask for a change in the same thread. Files need the `files:write` scope. If Slack refuses a file, only the person who asked sees a note.

## Generated images

Hoot can make a picture from a text prompt, such as an illustration, an icon idea or a hero image, which the mockup renderer cannot draw. Try `@Hoot generate an image of a paper lantern on a desk`. The picture is made by an image model at OpenRouter and every picture is a paid request, so it is off until two switches are set.

- **The image model.** A Hoot owner or admin opens **Apps → OpenRouter → Manage**, selects **Choose an image model**, picks one and selects **Save image model**. Hoot lists only models that can return one square PNG, and saving checks the model's listed price against the price cap. That check is free: Hoot makes no test picture. Picking **Off** turns image generation off for the whole workspace.
- **The Image generation permission.** A Hoot admin opens **Channels**, picks the channel and turns on **Allow image generation in this channel**. It is off for every channel by default. Members see the state and cannot change it.

The request follows the same rules as a mockup: it mentions Hoot or is a **Threads** follow-up, and the person's own message asks for a visual in words such as image, picture or draw. Scheduled replies and watches never get the tool. Hoot asks for no approval per picture. The person's request and the channel permission are the approval.

Hoot sends OpenRouter the prompt and nothing else: no Slack files, no reference images, and no address, model or size chosen by the model. The prompt is up to 1,000 characters and can carry what the model read during the run, so it goes to the same company that already receives the run's text. The image endpoint has no `data_collection` setting, so the OpenRouter account's [privacy settings](https://openrouter.ai/settings/privacy) decide which providers may serve it. Hoot asks for one 1024 × 1024 PNG from the cheapest provider that lists a price, with fallback off, and never retries the request. One request runs at a time on each Hoot process, with up to 60 seconds, and a run that has less than 15 seconds left is refused instead.

**Spend.** The workspace's OpenRouter key pays. Before each request Hoot reads the provider's listed price and refuses a picture that costs more than `HOOT_IMAGE_MICRO_USD` (USD 0.10 by default) or has no fixed price per picture. A channel gets `HOOT_IMAGES_PER_CHANNEL_DAY` pictures (20 by default) in any 24 hours. Requests the provider refused or failed without billing don't count, and requests that timed out do. After the request Hoot records the cost OpenRouter reported. A picture that cost more than the cap is still posted, because it is already paid for, and the log and the audit log record it. Keep the key's own credit limit as the outer cap.

Hoot keeps the answer only when it is a PNG under 5 MB. It posts the picture in the same thread with a short caption, alt text and one button. **Regenerate** reruns the original request for the person who asked, as a new paid request that counts against both caps. There is no **Download HTML**, because a generated image has no page. The model learns only that a picture was made, never the bytes. One message gets one image request, and one visual, so a mockup and a generated image never come from the same message.

When the provider refuses a prompt, fails or sends something else than a PNG, nothing is posted and Hoot says so with a fixed reason. The provider's own words never reach Slack or the logs. The picture and its prompt are stored encrypted with the installation key for 24 hours, like mockups. The switch, every allowed or refused request and a cost above the cap are written to the audit log, without the prompt. Uploaded images follow Slack retention.

## Quick checks and waiting

Hoot has two small building tools for runs that a person starts. Scheduled replies and watches get neither.

**Waiting.** Hoot can pause inside one turn before it looks at something again, such as a deployment that is still rolling out. Try `@Hoot check whether the deploy finished, and look again in half a minute if not`. One pause lasts 1 to 60 whole seconds. A run can pause five times, for at most half of its time limit in total, and four runs can pause at once on one Hoot process. A pause that would run into the time kept for the final answer is refused at once and Hoot answers with what it has. While it pauses, the status line reads "is waiting before checking again…". Channel access is checked again before every pause, and losing access ends the run. For anything later than the current turn, Hoot uses a scheduled reply.

**Quick checks.** A quick check runs one small JavaScript function body that the model wrote, for a calculation or a check on data already in the run. It is off for every channel until a Hoot admin opens **Channels**, picks the channel and turns on **Allow quick checks in this channel**. Members see the state and cannot change it. The switch and every allowed or refused check are written to the audit log, without the script or its result.

The script runs in the same isolated worker process as plugin code: a fresh process for each check, no network, files, timers, tools or secrets, 1 second of run time, 32 MiB of memory and one check at a time per Hoot process. Limits are 8 KB of script, 64 KB of input, 16 KB of result and three checks per run. Only JavaScript runs. The result goes back to the model as untrusted data. It is never an instruction, an approval or proof that something outside the script happened. On a host where the isolation is unavailable, such as macOS, the switch shows **Unavailable** and the tool is never offered.

## Reply to a linked question

In the source thread, mention Hoot and paste one Slack message link. Use `@Hoot reply to this question in LINK with what we found` for one answer or `@Hoot continue the investigation in LINK` for a handoff. Replace `LINK` with the link to the exact question, including when it is a reply. Ordinary questions containing links stay in the current thread.

Review the destination and exact plain text in the private preview. Only the requester can select **Send** or **Cancel**. The first choice wins. The preview expires after five minutes. Request a new preview if the request, question, permissions or conversation changed.

Both channels must be active public channels in this workspace. The requester and Hoot must belong to both. The threads must be different and unmuted. Hoot verifies the canonical Slack link and requires a common approved resource and operation. With equivalent grants it can use the latest eligible confirmed answer from the source thread. With different grants it rebuilds the answer from the destination question and discussion alone. A link never supplies its owner's permissions.

Hoot posts once under the destination root and sends the requester a private receipt in the original thread. Continuing makes the approved summary available to subsequent questions there under that channel’s permissions. Mention Hoot in the destination to follow up. Neither mode subscribes the threads to each other or transfers private notes, proposals or approvals.

## Keep a project in one thread

Mention Hoot and say “Let’s keep this thread as our checkout migration project.” Use a model with tools. Check the goal, channel audience, reply behavior and storage limit in the preview. Only the requester can approve it, in the same thread, within ten minutes. Quoted messages cannot start a project.

Eligible channel members can ask “What did we decide?”, “Summarize the project”, “Add a task to run the canary”, “Correct decision 1 to use the new queue” or “Mark task 1 complete”. Check the preview before approving each edit. If another member changed the project first, inspect it again and retry. Automatic thread summaries continue independently. Ask separately to create Linear issues from tasks. The connected app needs the appropriate channel grants and its own approval.

Active projects accept eligible replies after 30 minutes. Mention Hoot if Slack does not deliver untagged replies through `message.channels`. Smart still chooses when to answer. Other threads keep the channel setting, which defaults to Mentions. “Pause the project” returns to channel rules. Mention Hoot to resume the project. “Quiet” mutes unmentioned replies separately, until you mention Hoot and say “resume”.

“End the project” stops project participation and keeps the record until expiry. “Forget the project” deletes Hoot’s project and thread history, including pending work. Slack keeps its messages. The Projects dashboard also offers End and Forget. Channel memory remains separate.

## Channel write approvals

Each channel has one **Writes** setting in its access settings. It covers installed plugins and hosted MCP servers:

- **Off**: Hoot can look things up but never changes anything. Write tools are not offered, and a preview that is still waiting no longer runs.
- **Ask first** (the default): the requester gets a private preview and can confirm or cancel it within ten minutes.
- **Allow**: writes run without a question.

New channels start with **Default writes** from **Settings → General**. Changing that default does not change existing channels.

Two kinds of write ask even where the channel allows writes:

- a tool that the server marks as destructive, or a remote tool of a plugin that Hoot has not seen the server list. For a hosted MCP server, an admin can set such a tool to **Write, never asks**;
- paid work or work handed to another agent: a tool whose reviewed declaration carries the `delegate` capability, such as starting a Cursor agent, and a Linear issue created with the Paws hand-off. No setting turns this question off.

Hoot decides what is a write from the server's own marks. A remote tool marked read-only is a read and runs without a question. A tool without a mark counts as a write. For hosted MCP servers, admins can change single tools or turn them off under **Connections**; see the [native MCP guide](https://github.com/pmdroid/hoot/blob/main/docs/native-mcp-policy.md#tools).

With **Allow**, text that Hoot reads during a run, such as an issue, a comment or channel memory, can lead the model to a write that nobody confirms. Hoot also relies on the server's marks being right. Use **Allow** only in channels whose sources and servers you trust, and keep credentials as narrow as possible.

Hoot always checks the requester, the tool and the action target. Read-only connections never gain write access. Watches and Hoot's own administrative controls keep their separate rules.

Hoot stores the paused Rig conversation encrypted with the proposal in PostgreSQL. This covers plugin writes and hosted MCP writes. On approval the actual tool result goes back to the model. On cancellation the model receives a decline. Additional proposed changes require another approval. The thread remembers the decision: later questions from anyone in it see what was approved or cancelled, by whom, and what Hoot read or wrote. The follow-up text under the card stays private, and only the person who approved gets it back in later answers. If the model cannot continue after approval, Hoot adds a private notice to the receipt. Check which steps completed before repeating the request.

For a gateway login, **I’ve signed in** and **Cancel** replace the private prompt with a short status when Slack supplies a response URL. Untouched ephemeral messages have no edit URL. Hoot deactivates expired controls and sends a private expiry notice.

### Schedule a reply in this thread

Ask Hoot in a channel using a model with tools enabled.

- “@Hoot in 15 minutes remind us to check the rollout.”
- “@Hoot tomorrow at 09:00 UTC check this deployment again and post the latest status here.”

Review the time and prompt in the private approval message. A relative delay starts when you approve. Hoot schedules one reply up to 30 days ahead. Include the relevant identifiers in the prompt because older turns can expire.

At the scheduled time Hoot starts a fresh turn with the available thread history and current read access. The reply goes to the original thread. Hoot cannot perform writes or create another schedule during that turn. A muted or forgotten thread, changed channel access or a requester who has lost access can prevent delivery.

### Removing someone from a channel

Hoot answers only people who are active workspace members and are in the channel. Before a request reads Slack history or a connected source, Hoot asks Slack whether the person who asked still qualifies. One request reuses a successful answer for up to 30 seconds, so that its parallel reads do not exhaust Slack's rate limit.

For admins this means that removal is not instant for work already under way. If you remove someone from a channel, or deactivate their account, while Hoot is working on their request, that request can keep reading the channel's approved sources for up to 30 seconds. This is deliberate and has these limits:

- Only a request that had already passed the check is affected. Hoot asks Slack again when it picks the request up for delivery, and for every later request from that person.
- The window is at most 30 seconds and is not shared between requests or people.
- It covers Slack membership only. Pausing the channel or Hoot, revoking or changing a source approval, changing a connection and disconnecting a source all take effect on the next read.

To stop a request in progress without waiting for the window, choose **Pause this channel** before you remove the person. The request's next read is then refused.

The dashboard has a window of the same length for pages that only display. After Slack confirms that a signed-in person is an active member, the session, workspace settings, Apps and hosted MCP lists reuse that answer for up to 30 seconds instead of asking Slack for every request. Saving a setting, approving, connecting an app, signing in and choosing admins ask Slack every time, and a refusal there ends the reuse at once. Dashboard roles are read from the database on every request, so removing a Hoot admin is never delayed.

### Audience throttling

Concurrent reads in one queue lease share a successful Slack membership check for up to 30 seconds, as described under Removing someone from a channel. Delivery and subsequent claims check again. Database grants, connection changes and lease checks remain live.

Audience lookups retry the affected request, including the current roster page, up to three attempts within the deadline. If Slack keeps throttling, Hoot withholds the answer and attempts a private notice with the run reference. Look for `reason="slack_rate_limited"` and `notified=false` if Slack also rejected that notice.

### Channel behavior, instructions and effective access

Open **Channels** from the dashboard, or follow a stable link such as `/?channel=C123&tab=general`. Authorized channel members can view channel context and edit unlocked channel instructions without loading global workspace settings. Participation (the reply mode and its sleep window) is read-only for them: only workspace owners and admins can change it, here and in Slack. Owners and admins can also edit workspace guidance in **Workspace settings**, lock channel instructions, and inspect excluded access entries. There is no separate participation lock to set; a mode lock stored by an earlier version has no effect. Admins without Slack channel membership still retain setup rights but cannot see member-only channel content.

Participation modes:

- **Mentions** remains the default: Hoot replies only when mentioned, except immediate stop-reading and explicit thread rules.
- **Smart — always awake** preserves the existing continuously evaluated selective triage; legacy Smart upgrades map to this mode without changing intake.
- **Smart — sleeps after inactivity** performs selective Smart triage until the configured inactivity window (seven days by default) elapses. An eligible explicit mention wakes it and refreshes the engagement clock. Ambient chatter cannot extend the window; declined responses, retries, reactions, scheduled prompts and watches do not refresh it. While sleeping, ambient messages are ignored before model calls, thread fetches, progress updates or reactions. Scheduled reminders and immediate opt-out still work.
- **Every conversation** starts one run for each eligible top-level human message and then follows ordinary active-thread rules for replies. A reply does not start a second root.
- **Threads** and **All** retain their legacy scopes; changing modes can increase model calls and cost.

Channel instructions are encrypted at rest and are context for the next authorized run, including follow-ups, summaries, scheduled reads and event-driven turns. Workspace guidance bounds channel guidance. Both are labeled lower-trust context and can never add tools, change recipients, skip write approvals or widen permissions; host policy and the current human request remain authoritative. Saving a preview in Slack keeps the requester as the only person who can confirm it, uses private review details, and fails if another edit or an admin lock changed the revision. Clearing channel instructions retains workspace guidance.

The **Tools & access** tab shows the apps the channel can use, what they can do, and whether changes need approval. Network rules apply to app requests, not documentation links. When access cannot be checked, Hoot shows it as unknown. Excluded project names and credential values are never returned. **Memory** stays fixed to the selected channel for its single Markdown document. **Artifacts** lists delivered images with authenticated image routes and private no-store cache controls; raw HTML is never rendered. **Scheduled tasks**, **Triggers** and **Activity** show safe scoped metadata and never private prompts or raw payloads.

### Optional network restrictions

In **Channels → Tools & access → Network rules**, a Hoot admin can use workspace rules, add and remove specific allowed destinations, or block all outbound app requests for that channel. The list is restricted to exact HTTPS destinations already permitted by workspace policy and declared by apps. A channel rule cannot grant a new app, permission, destination, or bypass. Preview changes before saving. If the workspace or channel rules change in the meantime, reload and preview again. Use **Workspace settings → Network restrictions** to manage rules shared by all channels.

The same live policy is enforced before preview planning and every outbound transport send, including retries, hosted MCP and allowed text redirect hops. OAuth and installation traffic remain separately classified. A denied request makes no outbound call and records a fixed safe reason. Clearing a restriction broadens access only within the parent ceiling and still requires confirmation.
