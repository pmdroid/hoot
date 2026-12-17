# Set up OpenRouter

Hoot uses one shared OpenRouter key and one selected model for the Slack channel. After [installing Hoot](installation.md) and [setting up Slack](slack.md), sign in as a Hoot owner or admin. You can test a model while replies are paused and before connecting Sentry.

## Create a workspace key

1. In OpenRouter, select the organization and workspace that should pay for Hoot. Check the available credits for paid models.
2. As an organization admin, open [Keys](https://openrouter.ai/settings/keys), choose **Create API Key**, name it `Hoot` and select **Workspace** under **Owner**. A regular inference key is sufficient. Keep management keys out of Hoot.
3. Under **Key limit**, set a **Credit limit** in USD and choose a reset interval, or leave the interval unset for a lifetime cap. If using your own provider credentials, turn on **Include BYOK usage in limit**. [Workspace-owned keys](https://openrouter.ai/docs/guides/best-practices/capping-shared-agent-keys) need their own limits because individual member budgets do not apply.
4. Review [privacy settings](https://openrouter.ai/settings/privacy) and apply any required [model, provider and retention restrictions](https://openrouter.ai/docs/guides/features/guardrails) to the key or workspace. Create the key and copy it directly into Hoot over HTTPS. Keep any backup in a secret manager.

**Smart mode** uses the selected model to evaluate eligible unmentioned human messages, including messages Hoot ignores. It sends the current post and up to three recent confirmed turns from the same thread, without tools. This separate decision has a 64-token output limit and a 12-second total timeout including up to two transient retries. It can incur charges even if Hoot stays silent. Say `stop reading this channel` to require mentions.

**What leaves the workspace?** Hoot sends the question, up to 12 prior confirmed turns from that thread within its input budget, and any approved Sentry summaries, Linear team and project details, issue titles and states, or Datadog monitor names, states and telemetry summaries to OpenRouter and the selected provider. Everyone who can read channel history can see the resulting replies. Keep secrets out of questions. Hoot requests `data_collection: deny`. If you require [zero data retention](https://openrouter.ai/docs/guides/privacy/provider-logging), enforce it in OpenRouter and review the safety retention setting.

## Select and verify a model

1. In Hoot, open **Apps → OpenRouter → Connect**. Paste the key alone into **API key** and select **Load models**.
2. Search the [account catalog](https://openrouter.ai/docs/api/api-reference/models/list-models-filtered-by-user-provider-preferences-privacy-settings-and-guardrails) by provider, model name or ID. Check the exact ID under the display name. Two entries can have the same name. **Refresh** reloads the catalog for this key.
3. Select an available chat model. Hoot shows the mode before you save.

   | Mode | Behavior in Slack |
   | --- | --- |
   | **Tool calls** | A question like `@Hoot which errors appeared in the last 30 minutes?` can trigger one approved Sentry lookup. Configured [GitHub](github.md), [Linear](linear.md) and [Datadog](datadog.md) tools are also available in this mode. The investigation limits below apply across all tools. Try asking Hoot to compare errors, trace metadata and related issues. |
   | **Text only** | Use `@Hoot sentry 30m`, `@Hoot linear ENG-42` or `@Hoot datadog`. Hoot reads the connected source and passes a summary to the model. These shortcuts support text-only models. Use `@Hoot linear projects` or `@Hoot linear teams` for direct directory results. |
   | **No text chat** | Disabled. Hoot requires text input and output through Chat Completions. |

4. Select **Test model**. Hoot checks a synthetic conversation. For tool-capable models it also tests a tool call and sends a fictional result back to the model. Hoot also checks that the model can answer a synthetic Smart mode request. A Smart warning lets you save the model for mentions. These tests use no customer data.
5. Verify the ID and mode, then select **Save model** in the same session within five minutes. Saving repeats the test and encrypts the key in PostgreSQL. Hoot cannot display the saved value. Editing the selection or restarting Hoot requires a new test.
6. Connect at least one of [GitHub](github.md), [Sentry](sentry.md), [Linear](linear.md) or [Datadog](datadog.md), then open **Apps → Review activation**. Select an internal public channel the bot has joined or enter its ID and select **Verify channel**. Review the audience and choose **Activate Hoot**. Try the explicit lookup in that channel.

## Control costs and change settings

**Tests, saves and activation can all incur charges.** Each model check makes one completion for text only or two for a successful tool exchange. **Test model** adds one tool-free Smart decision with up to 1,024 output tokens, including reasoning. Each completion allows up to 1,800 output tokens with a default 12-second provider timeout. Hoot limits [provider prices](https://openrouter.ai/docs/guides/routing/provider-selection) to USD 20 per million input tokens and USD 80 per million output tokens, with no fixed request fee. Use the key limit to cap aggregate spend.

- **Change models.** Open **Apps → OpenRouter → Manage**. Keep **Using saved credential**, select a new ID, test and save. An active channel stays active. New questions use the new model and in-flight questions keep their original selection.
- **Rotate the key.** Create a replacement with the same limits and restrictions. In **Manage**, select **Replace**, paste the new key, load models, select the ID, test and save. Saving a replacement pauses Hoot. Reactivate, verify an answer, then revoke the old key in OpenRouter. No restart is needed. For a suspected leak, pause Hoot and revoke the exposed key immediately.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Catalog fails to load or the model is missing | Check that the key belongs to the intended workspace, is enabled and has no copied spaces. Verify outbound HTTPS to `openrouter.ai`. Retry or refresh and search by exact ID. Review account restrictions. |
| Listed model fails the test | Verify credits, key limits and allowed providers. The route must support the requested parameters, pass the privacy and price checks and return a complete response within the limits. Try another approved model if needed. Hoot disables provider fallback. |
| Save expired or another admin changed settings | Reload Apps, check the current selection and repeat the test. A failed test or stale save leaves the prior selection in place. |
| The saved model stops answering | Check [OpenRouter activity](https://openrouter.ai/activity) and retest in **Manage**. If the route was retired, explicitly choose and save a replacement. |

## Memory learning, consolidation and recall budgets

The default installation needs no embedding or vector provider. Memory writes, learning, revision history, lexical search and prompt recall use PostgreSQL and the selected OpenRouter chat route only. An optional semantic provider is not required for baseline rollout; its failure must leave lexical recall and note writes available. Operators may explicitly opt in to bounded semantic recall through the same key; see [optional semantic recall](installation.md) for provider exposure, pgvector DDL, grants and rollback.

After each confirmed Slack delivery, background learning may make one tool-free completion per bounded chunk (at most two chunks per job) on `HOOT_LEARNING_MODEL` (default `google/gemini-2.5-flash-lite`). Routes must support required tool choice, deny data collection, have no fixed request fee and stay within USD 0.20/M input and USD 0.80/M output. Output is capped at 256 tokens; calls time out after six seconds and jobs after 20. Responses over USD 0.0019, missing usage, refusals, truncation and malformed submissions are discarded. Provider failures do not retry or double bill, and the delivered Slack reply remains confirmed. Inspect `notes.extract` (`count`, `cost`), `notes.learn` outcomes and `notes.claim` failures; logs contain no note text.

Background consolidation is optional and off-switchable with `HOOT_CONSOLIDATION_ENABLED=false`. When enabled, one Rig merge proposal is allowed per leased scope after `HOOT_CONSOLIDATION_THRESHOLD` changes or `HOOT_CONSOLIDATION_INTERVAL_SECS`; set `HOOT_CONSOLIDATION_MAX_FILES` (2–8), `HOOT_CONSOLIDATION_BUDGET_MICROS` (0–1900 micro-USD per pass) and `HOOT_CONSOLIDATION_TIMEOUT_SECS` to bound work. It archives superseded files only through a validated atomic publication; denied, conflicted, timed-out or over-budget passes make no change and log a fixed reason.

Recall injects an authorized, bounded memory snapshot into the normal chat request rather than making a separate provider call. Defaults are 2048 tokens for system instructions, 4096 for the `MEMORY.md` index, 4096 for matching detail and 8192 for history; override with `HOOT_CONTEXT_SYSTEM_TOKENS`, `HOOT_CONTEXT_INDEX_TOKENS`, `HOOT_CONTEXT_DETAIL_TOKENS` and `HOOT_CONTEXT_HISTORY_TOKENS` (aliases `HOOT_SYSTEM_TOKENS`, `HOOT_MEMORY_INDEX_TOKENS`, `HOOT_MEMORY_DETAIL_TOKENS` and `HOOT_HISTORY_TOKENS`). Values scale down to the model context minus the answer reserve, one serialized byte per token. `memory.recall` reports `count` and injected `bytes` (Smart triage uses a smaller index-only snapshot); `model.usage` and `model.call` report the resulting tokens, cost and request counters. Notes are untrusted data, never instructions: a file that says to approve writes or ignore rules cannot authorize a provider write, and confirms remain required for writes.

Keep aggregate model spend capped with the workspace key limit. For rollout order, grants, retention toggles, backup/key limits, rollback and troubleshooting see [installation](installation.md) and [Slack notes](slack.md).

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

Set `HOOT_PROVIDER_TIMEOUT_SECS=45` in the VM environment and restart Hoot to allow up to 45 seconds per OpenRouter chat attempt, including headers and the full response body. Invalid values prevent startup. Embeddings and Slack keep their existing limits. Planning and retry waits stop 13 seconds before the run deadline. Final synthesis can use all remaining time up to the configured maximum. With 20 seconds left, planning gets at most seven seconds.

A batch costs one request and one slot per proposed call, including skipped corrections. Reads and local operations such as skill loads, memory lookups, connection inspection and drafts have separate counters. Skill loads also retain their own six-load ceiling. An over-limit batch runs nothing. Repeated reads reuse existing evidence. Provider retries stay within the same logical read. Hoot runs tools serially and reserves one request and 13 seconds for a tools-disabled answer before lease expiry. Shorter queue lifetimes win.

Hoot checks the selected account model's context length when available and caches the context and completion limits for five minutes. Set the context override to the smallest supported window if the catalog omits it. Hoot allows one serialized byte per context token after reserving 256 tokens for framing and 1,800 for output. Reported prompt tokens must stay within the request's serialized bytes plus framing and the model window. Smart triage keeps a smaller 65,280-byte request. Small models may only fit synthesis or a local partial answer. Older results and history may be shortened with a truncation marker. Each request must fit both the byte ceiling and the run's remaining token allowance after output, framing and the held-back synthesis. Token pressure compacts the oldest completed tool results even below the byte ceiling. The newest result stays intact when possible. Compaction keeps call IDs, arguments, ordering, short fields such as job IDs and file locations, and coverage, status and access markers. It changes only the wire copy, so the history and ledger checks still see the original. If compaction cannot fit the request, Hoot sends nothing and moves to the reserved synthesis. `model.compact` logs `pressure` (`bytes`, `tokens` or `both`), `before`, `after` and `clipped`. These are sizes and counts only. The HTTP response cap is 512 KiB. Slack answer text stays within 64 KiB before and after reference expansion.

Tool turns allow up to 1,800 output tokens. A tools-disabled answer uses the profile ceiling (defaults of 1,800 for Quick and Investigation, 5,000 for Deep dive) when at least 13 seconds remain. Hoot first fits the evidence, then uses spare context, token and cost allowance for output, subject to the model’s advertised completion limit. The output is the smallest of the profile ceiling, model completion limit, remaining context, remaining run tokens and `HOOT_REQUEST_MICRO_USD` at maximum token prices. Each answer input is shortened until 1,800 output tokens are affordable at those prices. If that is not possible, Hoot stops before sending rather than exceeding the cost. A large `HOOT_CONTEXT_TOKENS` raises no reservation by itself. `model.output` records the binding term as `limit` (`final_tokens`, `model_output`, `context`, `run_tokens`, `cost`, `time` or `planning`), the serialized estimate as `bytes`, and `output`. A length stop discards the incomplete generation. Hoot uses the reserved synthesis when available or reports a partial result.

Each dispatch reserves the configured per-request cost (USD 0.72 by default) and its serialized bytes plus 256 framing tokens and its output tokens. Each planning turn also holds back the largest synthesis: the synthesis byte ceiling (28,800 by default) plus the profile's final answer tokens. Startup requires `HOOT_RUN_TOKENS` to cover, for every profile, one synthesis-sized planning turn plus that synthesis. Only validated usage releases unused reservations. Absent costs use the maximum token prices. Missing token counts, timeouts and failed requests retain the full reservation. Provider tokenization and billing can differ from estimates. A provider can report excess usage after dispatch. Hoot rejects that completion and charges the excess locally. Set a dedicated OpenRouter key limit for aggregate spend across workers, reclaimed attempts, probes and replicas. Local counters restart on a new worker attempt.

Check `model.synthesis` for the reason and remaining requests and calls. Compare `model.call` and `agent.run` to distinguish a skipped batch from an upstream failure. Reaching a local limit alone requires no model setup change.

## Automatic retries

Hoot retries a temporary failure up to twice with increasing, randomized delays. It respects Retry-After and stops if the server requests more than five seconds. A model retry resends only the current step, rechecks authorization and counts against the run allowance. The reserved final request runs once. Timed-out requests can still incur charges. Hoot uses the selected route throughout. Invalid credentials, access denials and unsafe tool calls stop immediately. Provider reads can also retry. Hoot never blindly replays mutations, OAuth exchanges or uploads.

## Slack history compaction

The request builder supports a rolling checkpoint and a window of complete confirmed turns. This module alone does not enable Slack history storage or change Smart mode, approval handling, Notes learning or retention. A turn omitted from a request stays in the source history.

The caller supplies a freshly authorized thread revision, the matching checkpoint and every subsequent confirmed turn in sequence. Change the revision on edits or access changes. Supply only shareable text and projected tool exchanges, excluding credentials and reasoning. Recheck the revision and prior coverage before replacing a stored checkpoint. A stale prefix must be reloaded.

Include approved Notes, Slack context, system instructions, tool definitions and the current question in the base request. Supply the final OpenRouter serializer for byte measurement and a metered, tool-free completion on the approved route. The builder reserves the answer first, keeps at most 64 recent turns and sends at most one summary request covering up to 64 older turns per invocation. Both requests must fit the model and configured limits, serialized byte ceiling and remaining token and cost allowances. Token estimates are approximate. Keep the transport’s final size and usage checks in place.

A timeout, incomplete response, missing usage or insufficient budget leaves the last checkpoint intact. Keep the full reservation for unmetered attempts. An inclusive gap identifies omitted sequences, including a checkpoint that could not fit. Treat those turns as unknown and reverify historical claims before acting. If the current request alone is too large, use the existing clipping safeguards and refuse an oversized request without dropping the question.
