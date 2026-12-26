import { useEffect, useState } from "react";
import { client } from "./api";
import { Section, SelectRow } from "./controls";
import { Notice, useDashboard } from "./shared";

type Budget = {
  revision: number;
  question_micros: number | null;
  question_secs: number | null;
  question_turns: number | null;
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
  question_budget: number | null;
  month_budget: number | null;
};
type CostView = { month: string; budget: Budget; channels: ChannelCost[] };

const endpoint = "workspace/costs";
const DOLLAR = 1_000_000;
const questionChoices = [1, 2, 5, 10, 20, 50, 100].map((n) => n * DOLLAR);
const monthChoices = [10, 25, 50, 100, 250, 500, 1000, 5000].map((n) => n * DOLLAR);
const turnChoices = [25, 50, 100, 200, 500, 1000];
const minuteChoices = [5, 10, 15, 20, 30].map((n) => n * 60);

function dollars(micros: number) {
  if (micros > 0 && micros < DOLLAR / 100) return "under $0.01";
  return (micros / DOLLAR).toLocaleString("en-US", { style: "currency", currency: "USD" });
}
const whole = (micros: number) => "$" + (micros / DOLLAR).toLocaleString("en-US");
const limit = (micros: number | null) => (micros ? whole(micros) : "No limit");
const minutes = (seconds: number) => Math.round(seconds / 60) + " minutes";

/** The usual choices, and the stored value if it is not one of them. */
function choices(values: number[], stored: number | null, label: (n: number) => string) {
  return Array.from(new Set(values.concat(stored ? [stored] : [])))
    .sort((a, b) => a - b)
    .map((n) => ({ value: String(n), label: label(n) }));
}

function useCosts(request: ReturnType<typeof client>) {
  const [view, setView] = useState<CostView>();
  const [failure, setFailure] = useState<unknown>();
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  useEffect(() => {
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
    if (saving) return;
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
            Hoot works on a question until it is done or reaches one of these limits. Then it
            answers with what it found. Changes are saved right away.
          </p>
          <SelectRow
            label="Budget per question"
            help="The most one question may cost."
            value={String(budget.question_micros ?? "")}
            options={[
              { value: "", label: "No limit" },
              ...choices(questionChoices, budget.question_micros, whole),
            ]}
            disabled={saving}
            onChange={(value) => change({ question_micros: value ? Number(value) : null })}
          />
          <SelectRow
            label="Time per question"
            value={String(budget.question_secs ?? "")}
            options={[
              { value: "", label: "No limit" },
              ...choices(minuteChoices, budget.question_secs, minutes),
            ]}
            disabled={saving}
            onChange={(value) => change({ question_secs: value ? Number(value) : null })}
          />
          <SelectRow
            label="Turns per question"
            help="How often the model may be asked before it has to answer."
            value={String(budget.question_turns ?? "")}
            options={[
              { value: "", label: "No limit" },
              ...choices(turnChoices, budget.question_turns, String),
            ]}
            disabled={saving}
            onChange={(value) => change({ question_turns: value ? Number(value) : null })}
          />
          <SelectRow
            label="Monthly budget per channel"
            help="When a channel reaches it, Hoot stops answering there until next month."
            value={String(budget.channel_month_micros ?? "")}
            options={[
              { value: "", label: "No limit" },
              ...choices(monthChoices, budget.channel_month_micros, whole),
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
            <strong>{dollars(total)}</strong> this month. Months follow UTC.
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
                    <th scope="col">Per question</th>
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
                      <td>{row.questions ? dollars(row.month_micros / row.questions) : "–"}</td>
                      <td>{limit(row.month_budget ?? view.budget.channel_month_micros)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          <p>You can give a channel its own budget on the channel’s page.</p>
          {unpriced > 0 && (
            <p className="muted">
              OpenRouter did not report an exact price for {unpriced}{" "}
              {unpriced === 1 ? "request" : "requests"}, for example after a timeout. The real cost
              can be a little higher.
            </p>
          )}
        </Section>
      )}
    </div>
  );
}

/** One channel's costs and its own budgets, for Hoot admins. */
export function ChannelCosts({ csrf, channel }: { csrf: string; channel: string }) {
  const [request] = useState(() => client(new AbortController().signal, csrf));
  const { view, failure, saving, notice, save } = useCosts(request);
  const row = view?.channels.find((entry) => entry.channel === channel);
  const change = (next: { question_micros?: number | null; month_micros?: number | null }) =>
    void save("channels/" + encodeURIComponent(channel) + "/budget", {
      question_micros: row?.question_budget ?? null,
      month_micros: row?.month_budget ?? null,
      ...next,
    });
  return (
    <Section title="Costs">
      {!!failure && <Notice error={failure} />}
      {!view && !failure && <p role="status">Loading costs…</p>}
      {view && row && (
        <>
          <p>
            <strong>{dollars(row.month_micros)}</strong> this month for {row.questions}{" "}
            {row.questions === 1 ? "question" : "questions"}. Last month:{" "}
            {dollars(row.last_month_micros)}.
          </p>
          <SelectRow
            label="Budget per question"
            value={String(row.question_budget ?? "")}
            options={[
              {
                value: "",
                label: "Workspace default (" + limit(view.budget.question_micros) + ")",
              },
              ...choices(questionChoices, row.question_budget, whole),
            ]}
            disabled={saving}
            onChange={(value) => change({ question_micros: value ? Number(value) : null })}
          />
          <SelectRow
            label="Monthly budget"
            help="When it is used up, Hoot stops answering here until next month."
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
            onChange={(value) => change({ month_micros: value === "" ? null : Number(value) })}
          />
          {notice && <p role="status">{notice}</p>}
        </>
      )}
    </Section>
  );
}
