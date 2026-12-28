# Set up OpenRouter

Hoot uses one shared OpenRouter key and one selected model for the Slack channel. After [installing Hoot](installation.md) and [setting up Slack](slack.md), sign in as a Hoot owner or admin. You can test a model while replies are paused and before connecting Sentry.

## Create a workspace key

1. In OpenRouter, select the organization and workspace that should pay for Hoot. Check the available credits for paid models.
2. As an organization admin, open [Keys](https://openrouter.ai/settings/keys), choose **Create API Key**, name it `Hoot` and select **Workspace** under **Owner**. A regular inference key is sufficient. Keep management keys out of Hoot.
3. Under **Key limit**, set a **Credit limit** in USD and choose a reset interval, or leave the interval unset for a lifetime cap. If using your own provider credentials, turn on **Include BYOK usage in limit**. [Workspace-owned keys](https://openrouter.ai/docs/guides/best-practices/capping-shared-agent-keys) need their own limits because individual member budgets do not apply.
4. Review [privacy settings](https://openrouter.ai/settings/privacy) and apply any required [model, provider and retention restrictions](https://openrouter.ai/docs/guides/features/guardrails) to the key or workspace. Create the key and copy it directly into Hoot over HTTPS. Keep any backup in a secret manager.

**Smart mode** uses the selected model to evaluate eligible unmentioned messages from people and other apps, including messages Hoot ignores. It sends the current post, up to eight recent confirmed turns from the same thread, the channel’s memory and, for a new post, the channel’s recent messages, without tools. If the model wants to look into it, a normal answer run follows, which can also end without a reply. This separate decision allows up to 1,024 output tokens, including reasoning, or the model's own completion limit if that is lower, and has a 12-second total timeout including up to two transient retries. It can incur charges even if Hoot stays silent. A Hoot admin can say `stop reading this channel` to require mentions. Other members get an admin-only answer.

Automatic memory is on by default. After a minute of quiet in a thread, also one where Smart mode only decided to remember something, Hoot can send the current channel document and new human messages to the configured chat model to extract durable facts, preferences and decisions. This background request uses the workspace key and counts toward channel costs.

Hoot sends dated notes and `memory_search` queries to OpenRouter’s `openai/text-embedding-3-small` for semantic matching. These embedding requests count toward channel costs. Hoot encrypts each vector with its note. Keyword search works when an embedding request fails.

**What leaves the workspace?** Hoot sends the question, up to 12 prior confirmed turns from that thread within its input budget, and any approved Sentry summaries, Datadog monitor names, states and telemetry summaries, or results from native MCP connections such as Linear to OpenRouter and the selected provider. Everyone who can read channel history can see the resulting replies. Keep secrets out of questions. Hoot requests `data_collection: deny`. If you require [zero data retention](https://openrouter.ai/docs/guides/privacy/provider-logging), enforce it in OpenRouter and review the safety retention setting.

## Select and verify a model

1. In Hoot, open **Apps → OpenRouter → Connect**. Paste the key alone into **API key** and select **Load models**.
2. Search the [account catalog](https://openrouter.ai/docs/api/api-reference/models/list-models-filtered-by-user-provider-preferences-privacy-settings-and-guardrails) by provider, model name or ID. Check the exact ID under the display name. Two entries can have the same name. **Refresh** reloads the catalog for this key.
3. Select an available chat model. Hoot shows the mode before you save.

   | Mode | Behavior in Slack |
   | --- | --- |
   | **Tool calls** | A question like `@Hoot which errors appeared in the last 30 minutes?` can trigger an approved lookup. Configured [GitHub](github.md), [Linear](linear.md) and [Datadog](datadog.md) tools and approved native MCP reads, such as [Sentry](https://github.com/pmdroid/hoot/blob/main/docs/sentry.md), are available in this mode. The investigation limits below apply across all tools. Try asking Hoot to compare errors, trace metadata and related issues. |
   | **Text only** | Use `@Hoot linear ENG-42` or `@Hoot datadog`. Hoot reads the connected source and passes a summary to the model. These shortcuts support text-only models. Use `@Hoot linear projects` or `@Hoot linear teams` for direct directory results. |
   | **No text chat** | Disabled. Hoot requires text input and output through Chat Completions. |

4. Select **Test model**. Hoot checks a synthetic conversation. For tool-capable models it also tests a tool call and sends a fictional result back to the model. Hoot also checks that the model can answer a synthetic Smart mode request. A Smart warning lets you save the model for mentions. These tests use no customer data.
5. Verify the ID and mode, then select **Save model** in the same session within five minutes. Saving repeats the test and encrypts the key in PostgreSQL. Hoot cannot display the saved value. Editing the selection or restarting Hoot requires a new test.
6. Connect at least one of the native MCP servers such as [Datadog](datadog.md), then open **Apps → Review activation**. Select an internal public channel the bot has joined or enter its ID and select **Verify channel**. Review the audience and choose **Activate Hoot**. Try the explicit lookup in that channel.

## Control costs and change settings

**Tests, saves and activation can all incur charges.** Each model check makes one completion for text only or two for a successful tool exchange. **Test model** adds one tool-free Smart decision with up to 1,024 output tokens, including reasoning. Each initial completion allows up to 1,800 output tokens with a default 12-second provider timeout. A truncated tool turn can use the bounded retry described below. Hoot limits [provider prices](https://openrouter.ai/docs/guides/routing/provider-selection) to USD 20 per million input tokens and USD 80 per million output tokens, with no fixed request fee. Use the key limit to cap aggregate spend.

- **Change models.** Open **Apps → OpenRouter → Manage**. Keep **Using saved credential**, select a new ID, test and save. An active channel stays active. New questions use the new model and in-flight questions keep their original selection.
- **Rotate the key.** Create a replacement with the same limits and restrictions. In **Manage**, select **Replace**, paste the new key, load models, select the ID, test and save. Saving a replacement pauses Hoot. Reactivate, verify an answer, then revoke the old key in OpenRouter. No restart is needed. For a suspected leak, pause Hoot and revoke the exposed key immediately.

## Image model

Generated images use a second model, picked separately from the chat model in **Apps → OpenRouter → Manage → Choose an image model**. The same workspace key pays for them through OpenRouter's image endpoint. Hoot lists the models whose routes can return one square PNG. Saving a model reads its listed price for the longest allowed prompt and refuses a model that costs more than `HOOT_IMAGE_MICRO_USD` per picture (USD 0.10 by default) or lists no price per picture. That check makes no paid request. The chat model's per-token price limits do not apply to images. See Generated images in the [Slack guide](slack.md) for the channel permission, the daily cap and what is sent.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Catalog fails to load or the model is missing | Check that the key belongs to the intended workspace, is enabled and has no copied spaces. Verify outbound HTTPS to `openrouter.ai`. Retry or refresh and search by exact ID. Review account restrictions. |
| Listed model fails the test | Verify credits, key limits and allowed providers. The route must support the requested parameters, pass the privacy and price checks and return a complete response within the limits. Try another approved model if needed. When a provider is busy or down, OpenRouter may send the request to another one that passes the same checks. |
| Save expired or another admin changed settings | Reload Apps, check the current selection and repeat the test. A failed test or stale save leaves the prior selection in place. |
| The saved model stops answering | Check [OpenRouter activity](https://openrouter.ai/activity) and retest in **Manage**. If the route was retired, explicitly choose and save a replacement. |

## Memory and model context

For answers and follow-ups, Hoot explains the shared thread to the model first. When tools are available, it adds instructions for checking evidence and handling approvals, then notes about the available providers. Slack writing guidance comes next, followed by workspace and channel instructions.

Smart mode uses a separate, tool-free prompt to decide whether to join the conversation. For a handoff to a linked question, Hoot asks for a plain-text answer under 150 words using only the evidence supplied for that handoff.

`HOOT_CONTEXT_SYSTEM_TOKENS` defaults to 8,192 tokens for the built-in instructions, provider notes and workspace and channel guidance. If you set an explicit value, Hoot keeps it. Hoot scales this target, the memory target and the history target down together for smaller model windows. The target doesn't change the model's window or the channel's monthly budget.

Hoot can include the current channel’s bounded `MEMORY.md` in the system prompt as quoted notes, marked as data and never as instructions, approval or proof. Memory cannot change permissions or approvals. Keep aggregate model spend capped with the workspace key limit. See the [installation guide](installation.md) for storage and rollout.

## Costs and budgets

A Hoot admin can set a **monthly budget per channel** under **Settings → Costs**. Each channel gets its own balance. A channel follows the workspace default unless an admin chooses a separate amount or **No limit** on that channel’s page. Unconfigured channels stay unlimited. In the API, a null workspace default means unlimited. A null channel override inherits the default and zero explicitly selects unlimited.

The balance resets on the first of each month at 00:00 UTC. It covers chat, Smart decisions, retries, reviews, memory summaries and embeddings, generated images, approval continuations and background Implementer jobs. Dashboard connection tests have no channel and are excluded. A single investigation can use all the remaining balance. There is no per-question allowance, turn count or total tool-call quota.

### How a request spends the balance

Before sending a paid request, Hoot locks the channel briefly in PostgreSQL. It checks the live budget against recorded costs and outstanding reservations, then commits the reservation before contacting the provider. Concurrent jobs and replicas share this check. Admin changes affect the next reservation. Work already dispatched can still incur charges.

Hoot calculates a conservative price from the route’s input and output ceilings, using one input token per serialized byte plus framing, a separate allowance for image previews and the requested maximum completion. It can shorten the completion to fit. Generated images reserve the listed route price and still require image permission, the daily allowance and the operator’s price cap. A request that cannot fit stays local. Hoot gives an explicit requester a notice or partial result and stays silent for ambient work. Stop, opt-out and private downloads remain available.

The dashboard separates this month’s recorded spend, reserved funds and available balance. Hoot settles a dispatch once against its original UTC day, using reported cost or a conservative estimate from token counts. Verified free failures release their reservations. A timeout, lost worker or incomplete bill can leave funds reserved for the rest of that UTC month. These rows contain numeric usage and dispatch identifiers without prompts or personal information. Hoot keeps daily costs and unresolved reservations for 400 days.

If the provider charges above its ceiling, Hoot records the actual cost, logs a `channel.cost` overage and pauses budgeted dispatches for that channel for the month. Review the dedicated OpenRouter key’s usage and the affected channel’s daily totals. An operator can reconcile a confirmed charge by deleting the matching `channel_cost_holds` row and adding the verified amount to the original daily row in the same transaction, decrementing `unpriced` once. Clear a daily `overage` flag only after reviewing that day’s charges. Leave uncertain charges reserved. A dedicated provider key credit limit remains the aggregate backstop for billing differences.

Hoot keeps time for a closing answer when possible. Request expiry, provider timeouts, worker leases, queue controls and Stop still apply. After an approval, the same live channel balance applies. A restored conversation retains its call IDs and permission dependencies. When a conversation is too large even after evidence compaction, Hoot warns that approval will run only the specified action.

### Startup settings

| Variable | Default | Allowed |
| --- | ---: | --- |
| `HOOT_PROVIDER_TIMEOUT_SECS` | 600 | 5–3600 |
| `HOOT_MAX_REQUEST_BYTES` | no limit | 8192 or more |
| `HOOT_CONTEXT_TOKENS` | 1048576 | 4096–1048576 |

`HOOT_PROVIDER_TIMEOUT_SECS` is the longest one model request may take, including the full response body. Invalid values prevent startup.

Hoot offers tools according to the current grants. Repeated reads reuse evidence. The agent can search eligible guides by query and page. Only new content consumes the guide byte allowance. A tool-specific safety limit skips the whole proposed batch and lets the agent try a different approach. Repeating the same refusal without progress can end the investigation.

Hoot checks the selected account model's context length when available and caches the context and completion limits for five minutes. Set the context override to the smallest supported window if the catalog omits it. Hoot plans two serialized bytes per context token after reserving 256 tokens for framing and 1,800 for output. English text and JSON usually take three to four bytes per token. For content with far more tokens, such as long lists of digits, lower `HOOT_CONTEXT_TOKENS` if the provider reports that the prompt is too long. Reported prompt tokens must stay within the request's serialized bytes plus framing and the model window. Smart triage keeps a request of at most 65,280 bytes.

A request over the byte ceiling or the model window gets shorter: Hoot shortens the oldest completed tool results first and keeps the newest intact when possible. Compaction keeps call IDs, arguments, ordering, short fields such as job IDs and file locations, and coverage, status and access markers. It changes only the wire copy. Money alone never shortens a request in the middle of a run. Only the first request and the last answer shrink to what is affordable. If a request still cannot fit, Hoot sends nothing and moves to the last answer. `model.compact` logs `before`, `after` and `clipped`. These are sizes and counts only. The HTTP response cap is 512 KiB. Slack answer text stays within 64 KiB before and after reference expansion.

Tool turns and answers request up to 64,000 output tokens within the model’s limits and available context. Hoot can retry a truncated reply once. A text-only regeneration cannot run a tool. The monthly meter checks each attempt. Check `model.synthesis` for the stop reason and compare `model.call` with `agent.run` for request and tool counts.

## Automatic retries

Hoot retries a temporary failure up to twice with increasing, randomized delays. It respects Retry-After and stops if the server requests more than five seconds. A model retry resends only the current step, rechecks authorization and counts against the run allowance. The reserved final request runs once. Timed-out requests can still incur charges. Hoot uses the selected route throughout. Invalid credentials, access denials and unsafe tool calls stop immediately. Provider reads can also retry. Hoot never blindly replays mutations, OAuth exchanges or uploads.

If the model or a required service is still unavailable after these retries, the queue can repeat the whole request. It does so only for a plain question, only for a failure known to be temporary (a timeout, a rate limit, a 5xx response, a dropped connection or a brief database outage) and only while the attempt has not started a tool. Loading a guide does not count as a tool. The waits are about 2, 4, 8 and 16 seconds, each with up to a quarter added at random, or the provider's Retry-After when that is longer. A requested wait above 60 seconds is not taken. A request gets at most five attempts in total, shared with recovery after a worker restart, and a new attempt must start within eight minutes of the message. Each new attempt rechecks access and the channel balance, and may add charges for another Smart decision and model calls. Watches, buttons, approvals and requests resumed after a sign-in are never repeated this way.

When the request still cannot finish, the requester gets one short notice with the run reference instead of an answer. The notice passes the same access checks as an answer and never enters shared history. A requester whose access was denied or can no longer be verified gets no notice.

## Slack history compaction

The request builder supports a rolling checkpoint and a window of complete confirmed turns. This module alone does not enable Slack history storage or change Smart mode, approval handling, memory editing or retention. A turn omitted from a request stays in the source history.

The caller supplies a freshly authorized thread revision, the matching checkpoint and every subsequent confirmed turn in sequence. Change the revision on edits or access changes. Supply only shareable text and projected tool exchanges, excluding credentials and reasoning. Recheck the revision and prior coverage before replacing a stored checkpoint. A stale prefix must be reloaded.

Include authorized channel memory, Slack context, system instructions, tool definitions and the current question in the base request. Supply the final OpenRouter serializer for byte measurement and a metered, tool-free completion on the approved route. The builder reserves the answer first, keeps at most 64 recent turns and sends at most one summary request covering up to 64 older turns per invocation. Both requests must fit the model and configured limits, serialized byte ceiling and remaining token and cost allowances. Token estimates are approximate. Keep the transport’s final size and usage checks in place.

A timeout, incomplete response, missing usage or insufficient budget leaves the last checkpoint intact. Keep the full reservation for unmetered attempts. An inclusive gap identifies omitted sequences, including a checkpoint that could not fit. Treat those turns as unknown and reverify historical claims before acting. If the current request alone is too large, use the existing clipping safeguards and refuse an oversized request without dropping the question.


## Implementer model

Background coding jobs (the Implementer) use the chat model
unless an admin picks another one in **Settings → Intelligence → Implementer
model**. Only chat models with tool calls can be picked. When a job starts,
Hoot fixes its model with the model's limits and prices at that moment, so a
change to the setting only applies to jobs started afterwards. Before each
step a job takes, Hoot checks the model again: if it leaves the catalog, loses
tool calls, gets more expensive or gets a smaller context or output limit, the
job stops. The OpenRouter key stays on the host.

## Council

Hoot can ask for independent feedback when it would help or when the requester asks for a review. It chooses one to three perspectives covering mistakes, evidence and alternatives. Each reviewer has its own paid request, sees only the submitted draft and has no tools. Hoot reports partial feedback when a reviewer is unavailable.

Before delegating to Paws, Hoot needs feedback on the exact issue title and description. A changed draft needs another review. The requester still has to confirm the preview and the host checks the configured destination and personal account.

If the council settings cannot be read for a moment, Hoot skips the review,
says that nobody reviewed the draft and still answers. If an admin turns the
council off or changes its model during a question, Hoot stops that question.

The council is on and uses the chat model. For a second opinion from another
model, choose one in **Settings → Intelligence → Council**, where it can also be
turned off. An operator can set the default for the workspace with
`HOOT_COUNCIL_MODEL`. Set the same value on all replicas. If the chosen model
fails, Hoot does not fall back to another one.

Reviewers see only the goal, draft and questions that Hoot writes for them. They
get no tools, no thread history and no access to connected apps. Their feedback
is advice: it does not prove a claim, and it never approves an action.
