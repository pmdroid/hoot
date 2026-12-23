# Set up OpenRouter

Hoot uses one shared OpenRouter key and one selected model for the Slack channel. After [installing Hoot](installation.md) and [setting up Slack](slack.md), sign in as a Hoot owner or admin. You can test a model while replies are paused and before connecting Sentry.

## Create a workspace key

1. In OpenRouter, select the organization and workspace that should pay for Hoot. Check the available credits for paid models.
2. As an organization admin, open [Keys](https://openrouter.ai/settings/keys), choose **Create API Key**, name it `Hoot` and select **Workspace** under **Owner**. A regular inference key is sufficient. Keep management keys out of Hoot.
3. Under **Key limit**, set a **Credit limit** in USD and choose a reset interval, or leave the interval unset for a lifetime cap. If using your own provider credentials, turn on **Include BYOK usage in limit**. [Workspace-owned keys](https://openrouter.ai/docs/guides/best-practices/capping-shared-agent-keys) need their own limits because individual member budgets do not apply.
4. Review [privacy settings](https://openrouter.ai/settings/privacy) and apply any required [model, provider and retention restrictions](https://openrouter.ai/docs/guides/features/guardrails) to the key or workspace. Create the key and copy it directly into Hoot over HTTPS. Keep any backup in a secret manager.

**Smart mode** uses the selected model to evaluate eligible unmentioned human messages, including messages Hoot ignores. It sends the current post and up to three recent confirmed turns from the same thread, without tools. This separate decision allows up to 1,024 output tokens, including reasoning, or the model's own completion limit if that is lower, and has a 12-second total timeout including up to two transient retries. It can incur charges even if Hoot stays silent. A Hoot admin can say `stop reading this channel` to require mentions. Other members get an admin-only answer.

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
| Listed model fails the test | Verify credits, key limits and allowed providers. The route must support the requested parameters, pass the privacy and price checks and return a complete response within the limits. Try another approved model if needed. Hoot disables provider fallback. |
| Save expired or another admin changed settings | Reload Apps, check the current selection and repeat the test. A failed test or stale save leaves the prior selection in place. |
| The saved model stops answering | Check [OpenRouter activity](https://openrouter.ai/activity) and retest in **Manage**. If the route was retired, explicitly choose and save a replacement. |

## Memory and model context

Hoot can include the current channel’s bounded `MEMORY.md` in the normal chat request as quoted notes, marked as data and never as instructions, approval or proof. It does not make a separate extraction, consolidation, embedding or vector-search call. Memory cannot change permissions or approvals. Keep aggregate model spend capped with the workspace key limit. See the [installation guide](installation.md) for storage and rollout.

## Investigation limits

Hoot registers all authorized plugin tools with Rig on each tool-enabled request. This removes a discovery round trip and increases prompt size. Quick defaults to a 192 KiB request limit to accommodate the bundled catalog. Existing environment overrides, model context limits and spending caps still apply.

For tool-enabled questions Hoot asks the selected model to choose Quick, Investigation or Deep dive. The classifier treats diagnosing a CI failure and delegating the fix as Deep dive. For explicit delegation, Hoot asks the coding agent to inspect the source once the repository and failing location are clear. This tools-disabled classification has a five-second timeout and falls back to Quick. Smart mode decides whether to engage first. Classification, Smart decisions, retries, corrections and synthesis share the request allowance. On approval Hoot restores the spent budget and can extend the profile by up to three tool calls, three model requests and 30 seconds of active time per continuation. The global ceilings still apply across the chain. Token and cost reservations carry over. Human wait time does not consume active model time. The approval and sign-in tickets have separate expiry deadlines.

| Effort | Calls | Seconds | Model requests | Serialized request |
| --- | ---: | ---: | ---: | ---: |
| Quick | 10 | 60 | 11 | 192 KiB |
| Investigation | 25 | 180 | 26 | 256 KiB |
| Deep dive | 50 | 480 | 51 | 512 KiB |

Override any profile at startup with four comma-separated integers in order of tool calls (1–50), seconds (20–480), request bytes (8192–524288) and final answer tokens (1800–16000). For example, to allow longer answers and more exploration on short questions, use these settings.

```sh
HOOT_EFFORT_QUICK=25,180,262144,8000
HOOT_EFFORT_INVESTIGATION=50,480,524288,8000
HOOT_EFFORT_DEEP=50,480,524288,8000
HOOT_REQUEST_MICRO_USD=1500000
```

Global limits below still apply. The run cost limit must cover at least two request reservations. Invalid settings prevent startup.

| Variable | Default | Allowed |
| --- | ---: | --- |
| `HOOT_MAX_TOOL_CALLS` | 50 | 1–50 |
| `HOOT_MAX_PROVIDER_READS` | Call ceiling | 1 to call ceiling |
| `HOOT_MAX_LOCAL_CALLS` | Smaller of 20 and call ceiling | 1 to call ceiling |
| `HOOT_PROVIDER_TIMEOUT_SECS` | 12 | 5–120 |
| `HOOT_RUN_DEADLINE_SECS` | 480 | 20–480 |
| `HOOT_MAX_REQUEST_BYTES` | 524288 | 8192–524288 |
| `HOOT_CONTEXT_TOKENS` | 1048576 | 4096–1048576 |
| `HOOT_RUN_TOKENS` | 1000000 | 8192–10000000 |
| `HOOT_REQUEST_MICRO_USD` | 720000 | 720000–3600000 |
| `HOOT_RUN_MICRO_USD` | 5040000 | 1440000–36720000 |

Set `HOOT_PROVIDER_TIMEOUT_SECS=45` in the VM environment and restart Hoot to allow up to 45 seconds per OpenRouter chat attempt, including headers and the full response body. Invalid values prevent startup. Slack keeps its existing limits. Planning and retry waits stop 13 seconds before the run deadline. Final synthesis can use all remaining time up to the configured maximum. With 20 seconds left, planning gets at most seven seconds.

A batch costs one request and one slot per proposed call, including skipped corrections. Reads and local operations such as skill loads, memory lookups, connection inspection and drafts have separate counters. Skill loads also retain their own six-load ceiling. An over-limit batch runs nothing. Repeated reads reuse existing evidence. Provider retries stay within the same logical read. Hoot runs tools serially and reserves one request and 13 seconds for a last answer without new tool calls before lease expiry. That answer continues the same conversation, so it sees the thread, the question and every tool result. Hoot keeps the definitions of the tools already used and sends `tool_choice: "none"` if the model supports it. A tool call in this turn never runs. Shorter queue lifetimes win.

Hoot checks the selected account model's context length when available and caches the context and completion limits for five minutes. Set the context override to the smallest supported window if the catalog omits it. Hoot plans two serialized bytes per context token after reserving 256 tokens for framing and 1,800 for output. English text and JSON usually take three to four bytes per token. For content with far more tokens, such as long lists of digits, lower `HOOT_CONTEXT_TOKENS` if the provider reports that the prompt is too long. Reported prompt tokens must stay within the request's serialized bytes plus framing and the model window. A count above the plan is charged to the run as reported. Smart triage keeps a request of at most 65,280 bytes. Small models may only fit synthesis or a local partial answer. Older results and history may be shortened with a truncation marker. Each request must fit both the byte ceiling and the run's remaining token allowance after output, framing and the held-back synthesis. Token pressure compacts the oldest completed tool results even below the byte ceiling. The newest result stays intact when possible. Compaction keeps call IDs, arguments, ordering, short fields such as job IDs and file locations, and coverage, status and access markers. It changes only the wire copy, so the history and ledger checks still see the original. If compaction cannot fit the request, Hoot sends nothing and moves to the reserved synthesis. `model.compact` logs `pressure` (`bytes`, `tokens` or `both`), `before`, `after` and `clipped`. These are sizes and counts only. The HTTP response cap is 512 KiB. Slack answer text stays within 64 KiB before and after reference expansion.

Tool turns normally start with up to 1,800 output tokens. A directed visual request whose staging and rendering tools are both offered can start artifact planning with up to 4,000. On a length stop before the render, Hoot can retry once with those tools still offered, selecting the next artifact tool and targeting at least 8,000 tokens before applying the model, context, cost and run caps. Other truncated planning turns target the greater of 4,000 and the profile’s answer ceiling. A text-only final-answer retry keeps the original conversation and completed tool results but forbids new tool calls. When that retry has a larger output cap, its provider timeout can double up to 120 seconds, without extending the active run deadline or consuming time reserved for synthesis. No retry reuses truncated output. `model.call` reports the phase and output cap, and `model.output_retry` reports why a retry was skipped. If a retry cannot fit or also truncates, Hoot uses reserved synthesis when possible or reports a partial result.

Each dispatch reserves the configured per-request cost (USD 0.72 by default) and its planned tokens: half its serialized bytes, 256 framing tokens and its output. The cost check stays stricter and assumes one token per byte. Hoot uses the account-scoped exact model’s cached prices for supported token-only quotes and sends matching OpenRouter routing ceilings. If the catalog price is missing, unsupported or over the operator’s routing ceiling, Hoot keeps the conservative USD 20/M input and USD 80/M output bounds. Synthesis input scales with the configured request cost, byte and context ceilings and reserves at most half the run token ledger, including output. Only validated usage releases unused reservations; absent costs use the price ceiling sent with the request. Missing token counts, timeouts and failed requests keep the reservation. Provider tokenization and billing can differ from estimates, so set a dedicated OpenRouter key limit for aggregate spend across workers, retries, probes and replicas.

Check `model.synthesis` for the reason and remaining requests and calls. Compare `model.call` and `agent.run` to distinguish a skipped batch from an upstream failure. Reaching a local limit alone requires no model setup change.

## Automatic retries

Hoot retries a temporary failure up to twice with increasing, randomized delays. It respects Retry-After and stops if the server requests more than five seconds. A model retry resends only the current step, rechecks authorization and counts against the run allowance. The reserved final request runs once. Timed-out requests can still incur charges. Hoot uses the selected route throughout. Invalid credentials, access denials and unsafe tool calls stop immediately. Provider reads can also retry. Hoot never blindly replays mutations, OAuth exchanges or uploads.

If the model or a required service is still unavailable after these retries, the queue can repeat the whole request. It does so only for a plain question, only for a failure known to be temporary (a timeout, a rate limit, a 5xx response, a dropped connection or a brief database outage) and only while the attempt has not started a tool. Loading a guide does not count as a tool. The waits are about 2, 4, 8 and 16 seconds, each with up to a quarter added at random, or the provider's Retry-After when that is longer. A requested wait above 60 seconds is not taken. A request gets at most five attempts in total, shared with recovery after a worker restart, and a new attempt must start within eight minutes of the message. Each new attempt starts again with a fresh run allowance, repeats the Smart decision and effort classification and rechecks access, so it can add charges. Watches, buttons, approvals and requests resumed after a sign-in are never repeated this way.

When the request still cannot finish, the requester gets one short notice with the run reference instead of an answer. The notice passes the same access checks as an answer and never enters shared history. A requester whose access was denied or can no longer be verified gets no notice.

## Slack history compaction

The request builder supports a rolling checkpoint and a window of complete confirmed turns. This module alone does not enable Slack history storage or change Smart mode, approval handling, memory editing or retention. A turn omitted from a request stays in the source history.

The caller supplies a freshly authorized thread revision, the matching checkpoint and every subsequent confirmed turn in sequence. Change the revision on edits or access changes. Supply only shareable text and projected tool exchanges, excluding credentials and reasoning. Recheck the revision and prior coverage before replacing a stored checkpoint. A stale prefix must be reloaded.

Include authorized channel memory, Slack context, system instructions, tool definitions and the current question in the base request. Supply the final OpenRouter serializer for byte measurement and a metered, tool-free completion on the approved route. The builder reserves the answer first, keeps at most 64 recent turns and sends at most one summary request covering up to 64 older turns per invocation. Both requests must fit the model and configured limits, serialized byte ceiling and remaining token and cost allowances. Token estimates are approximate. Keep the transport’s final size and usage checks in place.

A timeout, incomplete response, missing usage or insufficient budget leaves the last checkpoint intact. Keep the full reservation for unmetered attempts. An inclusive gap identifies omitted sequences, including a checkpoint that could not fit. Treat those turns as unknown and reverify historical claims before acting. If the current request alone is too large, use the existing clipping safeguards and refuse an oversized request without dropping the question.


## Independent review

Independent review is off by default. An operator can set `HOOT_REVIEW_MODEL`
to a different text-chat model ID available to the existing OpenRouter key.
Set the same value on all replicas. A model matching the primary model is
not offered for review. The Intelligence page shows the configured reviewer,
not live route health.

The review tool performs an independent first pass using the objective and
permitted citation metadata (such as title, identifier and state), then
compares selected claims. It reports per-claim assessments and open questions.
This is advisory: citation metadata does not verify substantive research claims,
which remain unverified. It has no tools,
shell, history, or connector access. Review uses the same request allowance as
the rest of the turn and may be unavailable if the route or allowance is
insufficient. It never falls back to the primary model, authorizes an action,
or proves that a check ran in an external system. Disable by removing the
environment variable and restarting Hoot.
