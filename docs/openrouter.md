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
   | **Tool calls** | A question like `@Hoot which errors appeared in the last 30 minutes?` can trigger one approved Sentry lookup. Configured [GitHub](github.md), [Linear](linear.md) and [Datadog](datadog.md) tools are also available in this mode. Combine up to six distinct calls per investigation. Try asking Hoot to compare errors, trace metadata and related issues. |
   | **Text only** | Use `@Hoot sentry 30m`, `@Hoot linear ENG-42` or `@Hoot datadog`. Hoot reads the connected source and passes a summary to the model. These shortcuts support text-only models. Use `@Hoot linear projects` or `@Hoot linear teams` for direct directory results. |
   | **No text chat** | Disabled. Hoot requires text input and output through Chat Completions. |

4. Select **Test model**. Hoot checks a synthetic conversation. For tool-capable models it also tests a tool call and sends a fictional result back to the model. This uses no live Sentry data.
5. Verify the ID and mode, then select **Save model** in the same session within five minutes. Saving repeats the test and encrypts the key in PostgreSQL. Hoot cannot display the saved value. Editing the selection or restarting Hoot requires a new test.
6. Connect at least one of [GitHub](github.md), [Sentry](sentry.md), [Linear](linear.md) or [Datadog](datadog.md), then open **Apps → Review activation**. Select an internal public channel the bot has joined or enter its ID and select **Verify channel**. Review the audience and choose **Activate Hoot**. Try the explicit lookup in that channel.

## Control costs and change settings

**Tests, saves and activation can all incur charges.** Each model check makes one completion for text only or two for a successful tool exchange. After any Smart decision, an investigation can use up to seven completions. Each has a 64 KiB request limit, 1,800 output tokens and a 12-second provider timeout. Hoot limits [provider prices](https://openrouter.ai/docs/guides/routing/provider-selection) to USD 20 per million input tokens and USD 80 per million output tokens, with no fixed request fee. Use the key limit to cap aggregate spend.

- **Change models.** Open **Apps → OpenRouter → Manage**. Keep **Using saved credential**, select a new ID, test and save. An active channel stays active. New questions use the new model and in-flight questions keep their original selection.
- **Rotate the key.** Create a replacement with the same limits and restrictions. In **Manage**, select **Replace**, paste the new key, load models, select the ID, test and save. Saving a replacement pauses Hoot. Reactivate, verify an answer, then revoke the old key in OpenRouter. No restart is needed. For a suspected leak, pause Hoot and revoke the exposed key immediately.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Catalog fails to load or the model is missing | Check that the key belongs to the intended workspace, is enabled and has no copied spaces. Verify outbound HTTPS to `openrouter.ai`. Retry or refresh and search by exact ID. Review account restrictions. |
| Listed model fails the test | Verify credits, key limits and allowed providers. The route must support the requested parameters, pass the privacy and price checks and return a complete response within the limits. Try another approved model if needed. Hoot disables provider fallback. |
| Save expired or another admin changed settings | Reload Apps, check the current selection and repeat the test. A failed test or stale save leaves the prior selection in place. |
| The saved model stops answering | Check [OpenRouter activity](https://openrouter.ai/activity) and retest in **Manage**. If the route was retired, explicitly choose and save a replacement. |

## Investigation limits

Hoot allows six distinct tool calls across at most seven model requests, including retries. A parallel batch consumes one request and one call per tool. If the batch exceeds the remaining calls, Hoot skips the whole batch. A repeated lookup also stops further tool use.

Hoot sets aside one request and 13 seconds within the worker deadline to answer with tools disabled. It budgets USD 0.72 per attempt, including attempts with missing usage, and reserves space for the answer by removing tool schemas and clipping oversized evidence with a truncation marker. These local estimates do not replace the OpenRouter key limit. Hoot rechecks access before sending the final request. If the model cannot finish, Hoot reports a partial result with available references.

Check `model.synthesis` for the reason and remaining requests and calls. Compare `model.call` and `agent.run` to distinguish a skipped batch from an upstream failure. Reaching a local limit alone requires no model setup change.

## Automatic retries

Hoot retries a temporary failure up to twice with increasing, randomized delays. It respects Retry-After and stops if the server requests more than five seconds. A model retry resends only the current step, rechecks authorization and counts against the seven-request limit. The reserved final request runs once. Timed-out requests can still incur charges. Hoot uses the selected route throughout. Invalid credentials, access denials and unsafe tool calls stop immediately. Provider reads can also retry. Hoot never blindly replays mutations, OAuth exchanges or uploads.
