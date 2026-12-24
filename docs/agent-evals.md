# Agent evaluations

The offline unit, database and integration tests prove expected behavior for
scripted model responses. The agent evaluation instead gives Hoot ordinary
user messages and lets a real model decide what to do. It runs the existing
pilot with real PostgreSQL migrations, Hoot's worker, queue, policy, prompts,
tool discovery, memory and Slack delivery logic. Slack, identities and all
other services are synthetic. Only OpenRouter inference is live. No Linear,
GitHub, Slack or other production credential is needed.

## Run

Create a dedicated OpenRouter API key with a restricted spending budget.
For GitHub Actions, create a protected environment named `hoot-agent-evals`,
restrict deployment branches to main and individually reviewed branches, and
store the key as its secret `HOOT_EVAL_OPENROUTER_KEY`. Set the optional
environment variable `HOOT_EVAL_MODEL` to an exact tool-capable `:free`
model ID (the workflow defaults to `z-ai/glm-5.3:free`, subject to availability).
The **Agent evaluations** workflow runs nightly and can be dispatched manually
for a reviewed candidate once the workflow exists on the default branch.
Before that first merge, run the local command below from the reviewed draft
checkout with a dedicated key and disposable PostgreSQL. GitHub does not
allow manual dispatch of a workflow absent from the default branch.
The workflow is intentionally not required for generic PR CI: fork code
must not see the key. A missing secret, unavailable model, quota exhaustion
or failed scenario is not a green evaluation.

Locally, use a disposable PostgreSQL server and the normal build dependencies
from `make bootstrap`. Export the eval key from your local secret manager
without echoing it, then run:

```sh
DATABASE_URL=postgresql://localhost/hoot_test \
HOOT_EVAL_MODEL=z-ai/glm-5.3:free \
HOOT_EVAL_REPORT=/tmp/hoot-agent-eval.json \
make eval-agent
```

The eval validates the model against the authenticated OpenRouter catalog
before sending inference. It accepts only explicit `:free` model IDs, rejects
fallback models/routes, requires zero listed token prices, and enforces
zero prompt, completion and request price ceilings. Hoot's existing privacy
settings are retained. Each response must report zero cost. Keep a separate
provider-side spending restriction as defense in depth. The dedicated key
never goes into fixture configuration, prompts or reports. The suite caps
requests at 36 per invocation and spaces requests four seconds apart. The
free tier's quota and provider availability may change; see
[OpenRouter limits](https://openrouter.ai/docs/api_reference/limits).
Do not retry an entire failed suite repeatedly or substitute a paid model.

## What passes

The first scenario starts with no saved memory and uses random synthetic
markers so a pre-scripted answer cannot pass. Natural-language messages ask
the agent to:

1. Remember a channel's release rehearsal codename. The verifier reads the
   actual decrypted test document independently.
2. Recall it in a new thread for a second teammate after recreating the app
   using the same PostgreSQL database.
3. Correct it. The document and new-thread answer must use the new value and
   not the old one.
4. Answer from another channel without the stored value being present in the
   model input or answer; the other channel's document remains empty.
5. Answer a follow-up from a second teammate in the same thread without
   writing the transient detail into memory.
6. Forget the codename; the stored Markdown and new-thread recall no longer
   contain it. Independently check that the earlier persisted Hoot thread's
   stored recall is erased; Slack history itself is not deleted.

Each turn must have a successful real model inference and its response must
be delivered exactly once to the intended simulated Slack thread. The outcome checks never force particular tool calls or feed a scripted
model response. Inspect the JSON report for steps completed, model, request
count, safe tool names, provider failure classes, cost and timings, token counts,
and the first failed assertion. No raw prompts, model arguments or credentials
are uploaded. A behavior failure is different from a provider/route failure,
but neither is success. Real model variation is a reason to review failures,
not silently turn them into passes.

Future scenarios should reuse the same runtime fixture: tool discovery/Off,
multi-user thread ordering, approval continuation, issue clarification and
planning with a synthetic tracker, and artifact delivery. Real Linear OAuth,
Slack consent and other live integrations belong to an explicitly configured
test tenant suite, separate from this free-inference suite.
