import { useEffect, useState } from "react";
import { useDashboard } from "./shared";

type Counts = {
  eligible: number;
  used: number;
  calls: number;
  hits: number;
  empty: number;
  errors: number;
  timeouts: number;
  refused: number;
  truncated: number;
  p95: number | null;
};
type Totals = {
  runs: number;
  automatic: number;
  matched: number;
  searched: number;
  linkable: number;
  cited: number;
  unknown: number;
  tools: Counts[];
};
type Group = {
  runs: number;
  median: number | null;
  p95: number | null;
  tokens: number | null;
  measured: number;
  priced: number;
  micros: number;
};
type Report = {
  today: string;
  current: Totals;
  previous: Totals;
  daily: number[][];
  groups: Group[];
};
const names = ["Memory search", "Session search", "Transcript read"];
const modes = ["Neither tool", "Memory only", "Sessions only", "Both"];
function rate(n: number, d: number) {
  return d ? ((100 * n) / d).toLocaleString(undefined, { maximumFractionDigits: 1 }) + "%" : "—";
}
function ms(n: number | null) {
  return n === null ? "—" : n < 1000 ? n + " ms" : (n / 1000).toFixed(1) + " s";
}
function fraction(n: number, d: number) {
  return d ? n.toLocaleString() + " / " + d.toLocaleString() : "No samples";
}
function compare(now: Counts, prev: Counts) {
  if (!prev.eligible || !now.eligible) return "No comparison";
  const points = 100 * (now.used / now.eligible - prev.used / prev.eligible);
  return (points > 0 ? "+" : "") + points.toFixed(1) + " pp vs prior period";
}
export function RecallReport({ period, channel }: { period: number; channel: string }) {
  const { request } = useDashboard();
  const [background, setBackground] = useState(false);
  const [tool, setTool] = useState(1);
  const [retry, setRetry] = useState(0);
  const params = new URLSearchParams({ days: String(period), background: String(background) });
  if (channel) params.set("channel", channel);
  const url = "workspace/recall?" + params;
  const [state, setState] = useState<{ url: string; data?: Report }>();
  useEffect(() => {
    const controller = new AbortController();
    request<Report>(url, undefined, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setState({ url, data });
      })
      .catch(() => {
        if (!controller.signal.aborted) setState({ url });
      });
    return () => controller.abort();
  }, [url, request, retry]);
  const report = state?.url === url ? state.data : undefined;
  const c = report?.current;
  const t = c?.tools[tool];
  const max = Math.max(1, ...(report?.daily.map((d) => d[tool + 1]) ?? []));
  const date = (i: number) =>
    new Date(Date.parse(report!.today) - (period - 1 - i) * 86400000).toISOString().slice(0, 10);
  return (
    <section className="panel pad stack recall-report" aria-label="Agent recall">
      <div className="between">
        <div className="tight">
          <h2>Agent recall</h2>
          <p>
            {channel ? "Selected channel" : "All active channels"} ·{" "}
            {background ? "Background jobs" : "User questions"}
          </p>
        </div>
        <div className="row">
          <select
            aria-label="Run type"
            value={String(background)}
            onChange={(e) => setBackground(e.target.value === "true")}
          >
            <option value="false">User questions</option>
            <option value="true">Background jobs</option>
          </select>
          <select
            aria-label="Recall tool"
            value={tool}
            onChange={(e) => setTool(Number(e.target.value))}
          >
            {names.map((n, i) => (
              <option key={n} value={i}>
                {n}
              </option>
            ))}
          </select>
        </div>
      </div>
      {state?.url !== url ? (
        <p role="status">Loading recall metrics…</p>
      ) : !report || !c || !t ? (
        <div className="notice between">
          Recall metrics are unavailable.
          <button
            className="button"
            onClick={() => {
              setState(undefined);
              setRetry((n) => n + 1);
            }}
          >
            Retry
          </button>
        </div>
      ) : !c.runs ? (
        <p>No recorded runs for this selection.</p>
      ) : (
        <>
          <div className="recall-summary">
            <div>
              <small>Runs using the tool</small>
              <strong>{rate(t.used, t.eligible)}</strong>
              <small>
                {fraction(t.used, t.eligible)} eligible · {compare(t, report.previous.tools[tool])}
              </small>
            </div>
            <div>
              <small>Nonempty results</small>
              <strong>{rate(t.hits, t.hits + t.empty)}</strong>
              <small>{fraction(t.hits, t.hits + t.empty)} successful calls</small>
            </div>
            <div>
              <small>Calls per using run</small>
              <strong>{t.used ? (t.calls / t.used).toFixed(1) : "—"}</strong>
              <small>
                {t.calls} calls · p95 {ms(t.p95)}
              </small>
            </div>
          </div>
          {!t.eligible ? (
            <p>This tool was never offered in the selected runs.</p>
          ) : (
            <>
              <div className="recall-plot">
                <strong>{names[tool]} · runs per day</strong>
                <div className="recall-bars">
                  {report.daily.map((d, i) => {
                    const label =
                      date(i) + " · " + (d[0] ? d[tool + 1] + " of " + d[0] + " runs" : "No data");
                    return (
                      <span
                        key={i}
                        role="img"
                        title={label}
                        aria-label={label}
                        data-empty={!d[0]}
                        style={{ height: Math.max(3, (100 * d[tool + 1]) / max) + "%" }}
                      />
                    );
                  })}
                </div>
                <div className="between">
                  <small>{date(0)}</small>
                  <small>Peak {Math.max(...report.daily.map((d) => d[tool + 1]))} · UTC</small>
                  <small>{report.today}</small>
                </div>
              </div>
              <div className="recall-outcomes">
                {(
                  [
                    ["Empty", t.empty],
                    ["Truncated", t.truncated],
                    ["Errors", t.errors],
                    ["Timeouts", t.timeouts],
                    ["Refused", t.refused],
                  ] as const
                ).map(([label, n]) => (
                  <span key={label}>
                    {label} <strong>{n}</strong> <small>{rate(n, t.calls)}</small>
                  </span>
                ))}
              </div>
            </>
          )}
          <div className="recall-info">
            <strong>Across all tools</strong>
            <dl>
              {(
                [
                  ["Automatic memory in prompt", c.automatic, c.runs],
                  ["Session matches opened", c.matched, c.searched],
                  ["Delivered answers citing a source", c.cited, c.linkable],
                ] as const
              ).map(([name, count, total]) => (
                <div key={name}>
                  <dt>{name}</dt>
                  <dd>
                    {fraction(count, total)}
                    <strong>{rate(count, total)}</strong>
                  </dd>
                </div>
              ))}
            </dl>
            {c.unknown > 0 && (
              <small>Source attribution unavailable for {c.unknown} answers.</small>
            )}
          </div>
          <details>
            <summary>Compare time, tokens and cost</summary>
            <div className="recall-table">
              <table>
                <thead>
                  <tr>
                    {[
                      "Tools used",
                      "Runs",
                      "Median",
                      "p95",
                      "Median input tokens",
                      "Mean cost",
                      "Priced runs",
                    ].map((h) => (
                      <th key={h}>{h}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {report.groups.map((g, i) => (
                    <tr key={i}>
                      <th>{modes[i]}</th>
                      <td>{g.runs}</td>
                      <td>{ms(g.median)}</td>
                      <td>{ms(g.p95)}</td>
                      <td>
                        {g.tokens?.toLocaleString() ?? "—"}
                        {g.measured < g.runs ? " (" + g.measured + " measured)" : ""}
                      </td>
                      <td>{g.priced ? "$" + (g.micros / 1e6).toFixed(4) : "—"}</td>
                      <td>{fraction(g.priced, g.runs)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p>
              Runs are grouped by explicit calls. Harder questions may require more searches. Small
              samples and missing prices limit comparisons. Citations alone cannot establish answer
              accuracy.
            </p>
            <p>
              Check tool availability when usage drops and retention when searches come back empty.
              Use the <a href="/docs/recall">evaluation guide</a> to compare answer quality.
            </p>
          </details>
        </>
      )}
    </section>
  );
}
