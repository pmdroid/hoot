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
never goes into fixture configuration, prompts or reports. Each suite caps requests at 36 per invocation and globally spaces request starts four seconds apart, including council reviewers. The 11-suite full run can use up to 396 requests; check the key’s actual daily free quota first. Set the protected environment variable `HOOT_EVAL_NIGHTLY_SUITE=rotate` to run one suite per day under a smaller quota. The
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

## Complete harness suite

Run one group with `HOOT_EVAL_SUITE=repository make eval-agent` or run all
groups sequentially with `make eval-agent-all`. The latter writes one JSON
report per group in `HOOT_EVAL_REPORT_DIR` (default `/tmp/hoot-agent-evals`).
All groups run on fresh, independent databases and do not stop after the
first failed group. Actions runs all by default; choose one group manually
or set the nightly variable to `rotate` for a lower daily quota.

| Group | Agent-driven behaviors and independent assertions |
| --- | --- |
| memory | Remember, restart, recall, correction, channel isolation, multi-speaker thread and forget; persisted document and model inputs |
| memory_tools | Read, replace, append and surgical edit the actual Markdown document without losing unrelated content |
| conversation | Expand the thread, search recent posts, read channel history, react, deliver exact CSV, deny member setting changes, approve admin participation change |
| work | Execute a real isolated quick check, publish a plan, collect independent council feedback, wait then re-read, hide disabled check |
| artifacts | Stage and render HTML, revise, fail a render without raw HTML, choose image tool; synthetic renderer/image boundary, real persistence and delivery |
| approvals | Thread project requester approval, task add/inspect/complete, denied coworker confirmation, one scheduled wake, restricted scheduled tools |
| mcp | BM25 discovery before offering remote tools, real MCP read against localhost, write preview, wrong requester, approved write, replay, writes Off/Allow, forbidden team |
| repository | List available repo, snapshot, list root, grep, read exact line, token never reaches model |
| handoff | Independent review, Linear requester's personal identity and scoped delegate, approval, lost successful mutation response, one verified origin receipt, signed callback delivered to original requester once |
| plugin | SDK bundled guide, approved imported reference load, generic private picker, wrong requester selection, same-run resume then separate write approval, redacted failed read |
| recovery | Duplicate Slack admission, uncertain delivery reconciliation, native Stop fences the old worker lease |

All 29 ordinary internal agent tools are assigned to groups in the
source-checked inventory. Reports list which assigned tools the model
actually requested. A missing assigned tool fails the group; being offered or requested alone is not a pass.
Each scenario checks observable effects independently. The dedicated
`probe_connection` tool belongs to the setup-only model probe, not normal
user turns. Deterministic non-model actions (including private DM memory
commands, OAuth consent, webhook signature verification, migration and
admin UI setup) retain their existing offline tests; they are not evidence of
agent behavior. Real infrastructure Slack/Linear OAuth and live vendors
are separate test-tenant canaries. These tests do not prove actual image
generation or Chromium rendering: the renderer and image vendor are stubbed,
and only the free chat model is live.

### Evidence limits

The live suite is opt-in; compilation, inventory checks and ordinary CI
do not demonstrate that a free model passed these behaviors. The first
dedicated-key run may expose actual Hoot or model defects. Failures are
reported rather than fixed by scripted model choices or waived. The
inventory gate detects newly registered host operations requiring a
scenario assignment. Expand scenario coverage when new product flows or
permission combinations land, even if they do not introduce a tool.
