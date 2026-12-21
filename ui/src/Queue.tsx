import { useEffect, useState } from "react";
import { Section } from "./controls";
import { Notice, useDashboard } from "./shared";

type Counts = {
  running: number;
  queued: number;
  waiting: number;
  paused: number;
  stalled: number;
  charged: number;
  oldest_queued_ms: number | null;
  refused_last_hour: number;
};

type Run = {
  id: string;
  reference: string;
  channel: string;
  actor: string;
  stage: "read" | "send" | "reconcile";
  state: "running" | "queued" | "waiting" | "paused" | "stalled";
  kind: string;
  attempts: number;
  charged: boolean;
  age_ms: number;
};

type QueueView = {
  limits: { member_open_runs: number; channel_open_runs: number };
  totals: Counts & { refused_by_reason: { actor_budget: number; channel_budget: number } };
  channels: (Counts & { channel: string; name: string | null })[];
  runs: Run[];
  truncated: boolean;
};

const stages = { read: "Working", send: "Sending", reconcile: "Confirming" };
const states = {
  running: "Running",
  queued: "Queued",
  waiting: "Waiting",
  paused: "Paused",
  stalled: "Stalled",
};
const kinds: Record<string, string> = {
  mention: "Mention",
  follow_up: "Follow-up",
  ambient: "Channel message",
  project: "Project reply",
  button: "Button",
  approval: "Approval",
  scheduled: "Scheduled",
  watch: "Watch",
};

function age(ms: number | null) {
  if (ms == null) return "–";
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return seconds + " s";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return minutes + " min";
  return Math.round(minutes / 60) + " h";
}

/**
 * What is queued or running right now, for workspace admins. The host sends
 * identifiers, counts and timings only, never message text or answers.
 */
export function Queue() {
  const { request } = useDashboard();
  const [view, setView] = useState<QueueView>();
  const [failure, setFailure] = useState<unknown>();
  const [loading, setLoading] = useState(true);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    const abort = new AbortController();
    request<QueueView>("workspace/queue", undefined, abort.signal)
      .then((result) => {
        if (abort.signal.aborted) return;
        setView(result);
        setFailure(undefined);
      })
      .catch((error) => {
        if (!abort.signal.aborted) setFailure(error);
      })
      .finally(() => {
        if (!abort.signal.aborted) setLoading(false);
      });
    return () => abort.abort();
  }, [request, reload]);

  const names = new Map(view?.channels.map((entry) => [entry.channel, entry.name]));
  const channel = (id: string) => (names.get(id) ? "#" + names.get(id) : id);
  const refused = view?.totals.refused_by_reason;

  return (
    <Section
      title="Queue"
      actions={
        <button
          type="button"
          className="button"
          disabled={loading}
          onClick={() => {
            setLoading(true);
            setReload((value) => value + 1);
          }}
        >
          Refresh
        </button>
      }
    >
      <p>
        Requests Hoot has accepted and not yet answered. Message text and answers are never shown
        here.
      </p>
      {!!failure && <Notice error={failure} />}
      {!view && !failure && <p role="status">Loading the queue…</p>}
      {view && (
        <>
          <p>
            {view.totals.running} running, {view.totals.queued} queued, {view.totals.waiting}{" "}
            waiting, {view.totals.paused} paused, {view.totals.stalled} stalled. Oldest queued:{" "}
            {age(view.totals.oldest_queued_ms)}.
          </p>
          <p>
            Each member can have {view.limits.member_open_runs} open requests and each channel{" "}
            {view.limits.channel_open_runs}. Refused in the last hour:{" "}
            {view.totals.refused_last_hour}
            {refused && view.totals.refused_last_hour > 0
              ? " (" +
                refused.actor_budget +
                " member limit, " +
                refused.channel_budget +
                " channel limit)"
              : ""}
            . These limits are deployment-managed.
          </p>
          {view.channels.length === 0 ? (
            <p className="muted">Nothing is queued or running.</p>
          ) : (
            <div className="queue-scroll">
              <table className="queue-table">
                <caption>Channels</caption>
                <thead>
                  <tr>
                    <th scope="col">Channel</th>
                    <th scope="col">Running</th>
                    <th scope="col">Queued</th>
                    <th scope="col">Waiting</th>
                    <th scope="col">Paused</th>
                    <th scope="col">Stalled</th>
                    <th scope="col">Counted</th>
                    <th scope="col">Oldest queued</th>
                    <th scope="col">Refused, last hour</th>
                  </tr>
                </thead>
                <tbody>
                  {view.channels.map((entry) => (
                    <tr key={entry.channel}>
                      <th scope="row">{channel(entry.channel)}</th>
                      <td>{entry.running}</td>
                      <td>{entry.queued}</td>
                      <td>{entry.waiting}</td>
                      <td>{entry.paused}</td>
                      <td>{entry.stalled}</td>
                      <td>
                        {entry.charged} of {view.limits.channel_open_runs}
                      </td>
                      <td>{age(entry.oldest_queued_ms)}</td>
                      <td>{entry.refused_last_hour}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          {view.runs.length > 0 && (
            <div className="queue-scroll">
              <table className="queue-table">
                <caption>Open requests</caption>
                <thead>
                  <tr>
                    <th scope="col">Reference</th>
                    <th scope="col">Channel</th>
                    <th scope="col">Member</th>
                    <th scope="col">Kind</th>
                    <th scope="col">State</th>
                    <th scope="col">Stage</th>
                    <th scope="col">Attempts</th>
                    <th scope="col">Age</th>
                  </tr>
                </thead>
                <tbody>
                  {view.runs.map((run) => (
                    <tr key={run.id}>
                      <th scope="row">
                        <code>{run.reference}</code>
                      </th>
                      <td>{channel(run.channel)}</td>
                      <td>
                        <code>{run.actor}</code>
                      </td>
                      <td>{kinds[run.kind] ?? run.kind}</td>
                      <td>{states[run.state] ?? run.state}</td>
                      <td>{stages[run.stage] ?? run.stage}</td>
                      <td>{run.attempts}</td>
                      <td>{age(run.age_ms)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          {view.truncated && (
            <p className="muted">Only the first {view.runs.length} open requests are listed.</p>
          )}
        </>
      )}
    </Section>
  );
}
