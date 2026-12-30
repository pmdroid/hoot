# Agent recall

Ask “What did we try last time checkout timed out?” in an active Slack channel. For a useful source link, ask Hoot to cite the original message. For present guidance, Hoot gives current corrections in MEMORY.md precedence over earlier discussion.

## What Hoot can retrieve

* Automatic memory places channel notes in the prompt. A model can also call `memory_search` for dated notes by topic.
* `session_search` looks for phrases or keywords in other threads. It checks the latest 300 eligible exchanges, ranks exact matches first and returns the best match from up to five threads. Use distinctive terms, error codes or paths. The tool searches retained Slack conversations in place. There is no separate transcript ingestion queue or embedding service.
* `session_read` starts at a returned passage and reads up to five eligible exchanges in chronological order. Use the previous or next reference for adjacent exchanges. Each side of a passage contains up to 600 characters. Missing or filtered content can leave gaps.

These two session tools apply to interactive shared channel questions. They use confirmed exchanges eligible for automatic memory in the same channel and access revision. Muted threads, DMs, private follow-ups, debug transcripts, approval drafts and raw tool results are excluded. Disabling automatic memory prevents session retrieval. Forgetting a thread, expiry, removing access or clearing channel history makes affected passages unavailable. Searches respect both thread retention and the channel memory window. A retained daily note may outlive a thread. A transcript is a record of what participants said. Check the underlying system before acting on it.

## Reading Activity

Open **Recent activity → Daily totals & agent recall** as an admin. Select today, seven days or thirty days and choose a channel, run type and tool. The current UTC day may be incomplete. The chart shows daily counts of runs that used the selected tool. Pale bars mark days without observations.

* **Adoption** counts runs using a tool once, divided by runs offered the tool. The change is in percentage points against the preceding window. Repeated calls count toward calls per using run.
* **Nonempty results** divide successful calls returning matches by all successful calls. Inspect empty results, timeouts, failures and refusals separately. High usage with few matches can indicate poor queries or expired history.
* **Follow-through** counts runs that read a passage returned by session search. **Citations** count delivered answers containing a link to a returned source among answers with traceable sources. A source can be relevant even when no citation was requested.
* **Time and cost** group runs by explicit recall tools called. Median and p95 cover agent work, excluding Slack delivery. Input tokens count provider requests across the run. Mean spend includes only measured prices. Automatic context is counted separately. Harder questions can drive both cost and tool use.

Metrics begin after the upgrade. Recording is best effort, with one observation per run, retained up to 60 days. Timestamps, channel scope, opaque run and deletion identifiers, counters, outcomes and durations are stored locally. The dashboard receives aggregates. Query text, names, source links and transcript text stay out of metric records. Debug recording is unnecessary. Follow the [installation guide](installation.md) to apply migrations and runtime grants.

## Workspace insights

**Usage & costs** compares today, seven days or thirty days with the preceding UTC period. Cost per question divides all recorded spend by questions in that period. It is approximate when pricing is incomplete. Successful replies count interactive agent runs that finished successfully and had confirmed delivery. Average reply time runs from receipt to delivery confirmation for delivered requests.

Active users count each participant once per period, even across channels. Only eligible interactive runs contribute. A keyed pseudonym scoped to the workspace installation is stored with each observation for up to 60 days. It is never sent to the dashboard. The dashboard labels partial history and falls back to the last 24 hours of queue data before the first observation. Earlier runs cannot be backfilled.

App totals include background work. They count recorded tool calls, including repeated calls, and use the last run timestamp for last use. Errors include rejected, unavailable, failed and uncertain calls. Recent activity shows the last recorded app action for each accessible run. Metrics retain a registered app identifier, broad action category and outcome, without tool arguments, tool results or Slack message text. Connection display names come from current settings. Memory previews and revision details come from the existing channel document and change history.

## Compare answer quality

The primary measure is the share of historical questions with both the expected fact and a link to the correct exchange. Compare the same synthetic histories across memory alone, sessions alone and both. Two historical answers are in both the dated notes and the transcript. Two more, the unsuccessful timeout change and the final pool limit, appear only in the transcript. The opt-in pilot uses a disposable PostgreSQL database and a tool-capable free OpenRouter model. Set DATABASE_URL, HOOT_EVAL_MODEL and HOOT_EVAL_OPENROUTER_KEY in the test environment. No production Slack workspace is involved.

```sh
for mode in memory sessions both
do
  HOOT_EVAL_SUITE="recall_$mode" HOOT_EVAL_REPORT="/tmp/$mode.json" \
    cargo test --locked --lib pilot::evals::live_product_scenarios -- --ignored --exact --nocapture
done
node scripts/recall-report.mjs /tmp/memory.json /tmp/sessions.json /tmp/both.json
```

Supply additional triples in that order to compare repeated trials with the same model and fixture revision. The reporter rejects incomplete trials and provider failures. The case scores check expected tokens and source links. Review ambiguous claims manually. Check paired gains, losses, current corrections, missed lookups, unnecessary reads and response time before drawing conclusions. The free-model comparison measures token use. Use dashboard observations for priced production traffic.

During rollout, review a small weekly sample of past-work questions in their original channel, including skipped searches. Record only aggregate categories such as supported, wrong source, missed evidence, stale guidance or insufficient evidence. Reproduce failures with synthetic examples. Treat small or inconsistent gains as inconclusive. Stop rollout if a restricted source is disclosed.
