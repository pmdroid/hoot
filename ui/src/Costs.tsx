import { useEffect, useState } from "react";
import type { client } from "./api";
import { Section, SelectRow } from "./controls";
import { Notice, useDashboard } from "./shared";

type Budget = {
  revision: number;
  channel_month_micros: number | null;
};
type ChannelCost = {
  channel: string;
  name: string | null;
  month_micros: number;
  last_month_micros: number;
  today_micros: number;
  questions: number;
  unpriced: number;
  reserved_micros: number;
  overage: boolean;
  month_budget: number | null;
};
type CostView = { month: string; budget: Budget; channels: ChannelCost[] };

const endpoint = "workspace/costs";
const DOLLAR = 1_000_000;
const monthChoices = [10, 25, 50, 100, 250, 500, 1000, 5000].map((n) => n * DOLLAR);

export function dollars(micros: number) {
  if (micros > 0 && micros < DOLLAR / 100) return "under $0.01";
  return (micros / DOLLAR).toLocaleString("en-US", { style: "currency", currency: "USD" });
}
const whole = (micros: number) => "$" + (micros / DOLLAR).toLocaleString("en-US");
export const limit = (micros: number | null) => (micros ? whole(micros) : "No limit");

function available(row: ChannelCost, budget: Budget) {
  const cap = row.month_budget ?? budget.channel_month_micros;
  if (!cap) return "No limit";
  if (row.overage) return "Paused for review";
  const left = Math.max(0, cap - row.month_micros - row.reserved_micros);
  return dollars(left);
}

/** The usual choices, and the stored value if it is not one of them. */
function choices(values: number[], stored: number | null, label: (n: number) => string) {
  return Array.from(new Set(values.concat(stored ? [stored] : [])))
    .sort((a, b) => a - b)
    .map((n) => ({ value: String(n), label: label(n) }));
}

export function budgetOptions(stored: number | null) {
  return choices(monthChoices, stored, whole);
}

export function useCosts(request?: ReturnType<typeof client>) {
  const [view, setView] = useState<CostView>();
  const [failure, setFailure] = useState<unknown>();
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  useEffect(() => {
    if (!request) return;
    const abort = new AbortController();
    request<CostView>(endpoint, undefined, abort.signal)
      .then((result) => {
        if (abort.signal.aborted) return;
        setView(result);
        setFailure(undefined);
      })
      .catch((error) => {
        if (!abort.signal.aborted) setFailure(error);
      });
    return () => abort.abort();
  }, [request, reload]);

  async function save(path: string, body: object) {
    if (saving || !request) return;
    setSaving(true);
    setFailure(undefined);
    setNotice("");
    try {
      setView(await request<CostView>(path, body));
      setNotice("Saved.");
    } catch (error) {
      setFailure(error);
    } finally {
      setSaving(false);
    }
  }
  return { view, failure, saving, notice, save, refresh: () => setReload((n) => n + 1) };
}

/** Workspace budgets and what every channel spent, for Hoot admins. */
export function Costs() {
  const { request } = useDashboard();
  const { view, failure, saving, notice, save, refresh } = useCosts(request);
  const budget = view?.budget;
  const total = view?.channels.reduce((sum, row) => sum + row.month_micros, 0) ?? 0;
  const unpriced = view?.channels.reduce((sum, row) => sum + row.unpriced, 0) ?? 0;
  const change = (next: Partial<Budget>) => void save(endpoint, { ...budget, ...next });
  return (
    <div className="stack">
      {!!failure && <Notice error={failure} />}
      {!view && !failure && <p role="status">Loading costs…</p>}
      {budget && (
        <Section title="Budget">
          <p>
            Each channel shares one budget across chat, background jobs, images and memory. Hoot
            reserves funds before each request. Changes are saved right away.
          </p>
          <SelectRow
            label="Monthly budget per channel"
            help="Applies to each channel unless it has its own setting. Resets on the first day of each month in UTC."
            value={String(budget.channel_month_micros ?? "")}
            options={[
              { value: "", label: "No limit" },
              ...budgetOptions(budget.channel_month_micros),
            ]}
            disabled={saving}
            onChange={(value) => change({ channel_month_micros: value ? Number(value) : null })}
          />
          {notice && <p role="status">{notice}</p>}
        </Section>
      )}
      {view && (
        <Section
          title="Costs by channel"
          actions={
            <button type="button" className="button" disabled={saving} onClick={refresh}>
              Refresh
            </button>
          }
        >
          <p>
            <strong>{dollars(total)}</strong> this month. Months follow UTC. Reserved funds cover
            pending requests and uncertain charges after interruptions.
          </p>
          {view.channels.length === 0 ? (
            <p className="muted">No channel has used Hoot yet.</p>
          ) : (
            <div className="queue-scroll">
              <table className="queue-table">
                <caption>Costs by channel</caption>
                <thead>
                  <tr>
                    <th scope="col">Channel</th>
                    <th scope="col">Today</th>
                    <th scope="col">This month</th>
                    <th scope="col">Last month</th>
                    <th scope="col">Questions</th>
                    <th scope="col">Reserved</th>
                    <th scope="col">Available</th>
                    <th scope="col">Monthly budget</th>
                  </tr>
                </thead>
                <tbody>
                  {view.channels.map((row) => (
                    <tr key={row.channel}>
                      <th scope="row">{row.name ? "#" + row.name : row.channel}</th>
                      <td>{dollars(row.today_micros)}</td>
                      <td>{dollars(row.month_micros)}</td>
                      <td>{dollars(row.last_month_micros)}</td>
                      <td>{row.questions}</td>
                      <td>{dollars(row.reserved_micros)}</td>
                      <td>{available(row, view.budget)}</td>
                      <td>{limit(row.month_budget ?? view.budget.channel_month_micros)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          <p>You can give a channel its own budget on the channel’s page.</p>
          {view.channels.some((row) => row.overage) && (
            <p role="alert">
              A provider charged more than quoted. Review the provider invoice before resuming
              affected budgeted channels.
            </p>
          )}
          {unpriced > 0 && (
            <p className="muted">
              OpenRouter did not report an exact price for {unpriced}{" "}
              {unpriced === 1 ? "request" : "requests"}. Totals include estimates where token counts
              are available.
            </p>
          )}
        </Section>
      )}
    </div>
  );
}

/** One channel's costs and its own budgets, for Hoot admins. */
export function ChannelCosts({
  costs,
  channel,
}: {
  costs: ReturnType<typeof useCosts>;
  channel: string;
}) {
  const { view, failure, saving, notice, save } = costs;
  const row = view?.channels.find((entry) => entry.channel === channel);
  const change = (month_micros: number | null) =>
    void save("channels/" + encodeURIComponent(channel) + "/budget", { month_micros });
  return (
    <Section title="Costs">
      {!!failure && <Notice error={failure} />}
      {!view && !failure && <p role="status">Loading costs…</p>}
      {view && !row && <p>No costs recorded for this channel this month.</p>}
      {view && row && (
        <>
          <p>
            <strong>{dollars(row.month_micros)}</strong> this month for {row.questions}{" "}
            {row.questions === 1 ? "question" : "questions"}. Last month was{" "}
            {dollars(row.last_month_micros)}.
          </p>
          <p>
            Reserved {dollars(row.reserved_micros)} · Available {available(row, view.budget)}
          </p>
          <SelectRow
            label="Monthly budget"
            help="When exhausted, paid work pauses here until next month or a budget increase."
            value={String(row.month_budget ?? "")}
            options={[
              {
                value: "",
                label: "Workspace default (" + limit(view.budget.channel_month_micros) + ")",
              },
              { value: "0", label: "No limit" },
              ...choices(monthChoices, row.month_budget, whole),
            ]}
            disabled={saving}
            onChange={(value) => change(value === "" ? null : Number(value))}
          />
          {notice && <p role="status">{notice}</p>}
        </>
      )}
    </Section>
  );
}
