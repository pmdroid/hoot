import { useLocation, useNavigate } from "react-router";
import { EventFeed, serviceName } from "./Activity";
import { budgetOptions, dollars, useCosts } from "./Costs";
import { Heading, Notice, useDashboard } from "./shared";
import { UsageMetrics, WorkspaceOverview, channelHref, type Metric } from "./WorkspaceOverview";
import {
  ChannelName,
  durationLabel,
  rate,
  PeriodPicker,
  useWorkspaceUsage,
} from "./WorkspaceUsage";

export function RecentActivity() {
  const route = useNavigate();
  const daily = new URLSearchParams(useLocation().search).has("daily");
  if (daily) return <WorkspaceOverview onLatest={() => void route("/?activity")} />;
  return (
    <>
      <div className="report-heading">
        <Heading>Recent activity</Heading>
        <p>Latest events from your Slack channels.</p>
      </div>
      <EventFeed />
      <div>
        <button className="link" onClick={() => void route("/?activity&daily")}>
          Daily totals &amp; agent recall
        </button>
      </div>
    </>
  );
}

function MonthlyBudget({
  name,
  disabled,
  value,
  change,
  channel = false,
}: {
  name: string;
  disabled: boolean;
  value: number | null;
  change: (v: number | null) => void;
  channel?: boolean;
}) {
  return (
    <select
      aria-label={name}
      disabled={disabled}
      value={value ?? ""}
      onChange={(e) => change(e.target.value === "" ? null : Number(e.target.value))}
    >
      <option value="">{channel ? "Default" : "No limit"}</option>
      {channel && <option value="0">No limit</option>}
      {budgetOptions(value).map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

export function UsagePage() {
  const { settings, request, navigate, navigateHref } = useDashboard();
  const route = useNavigate();
  const metric = new URLSearchParams(useLocation().search).get("metric");
  const selected: Metric = metric === "micros" || metric === "requests" ? metric : "questions";
  const usage = useWorkspaceUsage(request);
  const { data, period, report, failed, retry, changePeriod } = usage;
  const { view, failure, saving, notice, save, refresh } = useCosts(request);
  const people = selected === "requests" && report?.activity;
  const history = usage.since ? usage.windowStats : undefined;
  const total = history?.total;
  const questions = data?.current.reduce((sum, day) => sum + day.questions, 0) ?? 0;
  const spend = data?.current.reduce((sum, day) => sum + day.micros, 0) ?? 0;
  const apps = Object.entries(history?.apps ?? {}).sort(([, a], [, b]) => b.calls - a.calls);
  const title =
    selected === "micros"
      ? "Spend"
      : people
        ? "Active users"
        : selected === "requests"
          ? "Model requests"
          : "Questions";
  const limits = new Map(view?.channels.map((c) => [c.channel, c]));
  const channels = settings.channels ?? [];
  const registered = new Set(channels.map((c) => c.id));
  const historical = new Set(
    [...limits.keys(), ...(data?.channels.keys() ?? [])].filter((id) => !registered.has(id)),
  );
  return (
    <>
      <div className="report-heading between">
        <div>
          <Heading>Usage &amp; costs</Heading>
          <p>Compare channel usage and set monthly spending limits.</p>
        </div>
        <PeriodPicker period={period} onChange={changePeriod} />
      </div>
      {failed ? (
        <div className="notice between" role="alert">
          Usage data is unavailable.
          <button className="button" onClick={retry}>
            Retry
          </button>
        </div>
      ) : (
        !data && <p role="status">Loading usage…</p>
      )}
      <UsageMetrics
        usage={usage}
        selected={selected}
        onSelect={(key) => void route("/?usage&metric=" + key)}
      />
      {!!failure && (
        <div className="between">
          <Notice error={failure} />
          <button className="button" onClick={refresh}>
            Retry
          </button>
        </div>
      )}
      {notice && <p role="status">{notice}</p>}
      <section className="panel breakdown">
        <div className="overview-title between">
          <h2>{title} by channel</h2>
        </div>
        <div className="between breakdown-labels">
          <span>Channel</span>
          <span>Monthly budget</span>
        </div>
        {[
          ...channels,
          ...Array.from(historical, (id) => ({ id, name: limits.get(id)?.name ?? id })),
        ].map((c) => {
          const cost = limits.get(c.id);
          const stats = data?.channels.get(c.id);
          const count = people
            ? history
              ? (history.channels[c.id]?.users ?? 0)
              : (people.by_channel?.[c.id] ?? 0)
            : (stats?.[selected] ?? 0);
          const unit = people ? "user" : selected === "requests" ? "request" : "question";
          const formatted =
            selected === "micros"
              ? dollars(count)
              : count.toLocaleString() + " " + unit + (count === 1 ? "" : "s");
          return (
            <div key={c.id} className="report-item row">
              {historical.has(c.id) ? (
                <ChannelName name={c.name} />
              ) : (
                <button className="grow" onClick={() => navigateHref(channelHref(c))}>
                  <ChannelName name={c.name} />
                </button>
              )}
              <span className="number">
                {!data || (people && !history && !people.by_channel) ? "—" : formatted}
              </span>
              {cost?.name ? (
                <MonthlyBudget
                  name={c.name + " monthly budget"}
                  disabled={saving}
                  channel
                  value={cost.month_budget}
                  change={(month_micros) =>
                    void save("channels/" + encodeURIComponent(c.id) + "/budget", { month_micros })
                  }
                />
              ) : (
                <span>—</span>
              )}
            </div>
          );
        })}
        {!channels.length && !historical.size && (
          <p className="overview-footer">No configured channels.</p>
        )}
        <p className="budget-note">
          {people && !history && "Active users cover the last 24 hours. "}
          {usage.since &&
            usage.coverage < period &&
            "Run and app metrics are available from " + usage.since + ". "}
          A user can appear in multiple channels. The budget menu sets a monthly limit for each
          channel independently of the reporting period.{" "}
          {data?.estimated && "Some requests have estimated or missing prices."}
        </p>
      </section>
      {view && (
        <section className="panel report-item between">
          <strong>Default monthly budget per channel</strong>
          <MonthlyBudget
            name="Default budget"
            value={view.budget.channel_month_micros}
            disabled={saving}
            change={(channel_month_micros) =>
              void save("workspace/costs", { ...view.budget, channel_month_micros })
            }
          />
        </section>
      )}
      {data && (
        <section className="panel" aria-label="Performance">
          <div className="overview-title between">
            <h2>Performance</h2>
          </div>
          <dl className="performance-grid">
            <div>
              <dt>Cost per question</dt>
              <dd>{questions ? (data.estimated ? "≈ " : "") + dollars(spend / questions) : "—"}</dd>
            </div>
            <div>
              <dt>Successful replies</dt>
              <dd>{total ? rate(total.successes, total.runs) : "—"}</dd>
            </div>
            <div>
              <dt>Average reply time</dt>
              <dd>{total?.average_ms != null ? durationLabel(total.average_ms) : "—"}</dd>
            </div>
          </dl>
          <p className="overview-footer">
            Cost includes all recorded spend. Success counts agent runs with a confirmed reply out
            of {total?.runs.toLocaleString() ?? "0"} recorded user runs.
          </p>
        </section>
      )}
      {!!apps.length && (
        <section className="panel" aria-label="App usage">
          <div className="overview-title between">
            <h2>App usage</h2>
          </div>
          <div className="app-stats breakdown-labels">
            <span>App</span>
            <span>Calls</span>
            <span>Error rate</span>
            <span>Last used</span>
          </div>
          {apps.map(([id, app]) => (
            <div key={id} className="app-stats report-item">
              <strong>{app.display || serviceName(id, settings.plugins)}</strong>
              <span>{app.calls.toLocaleString()}</span>
              <span>{rate(app.errors, app.calls)}</span>
              <time dateTime={app.last} title={new Date(app.last).toLocaleString()}>
                {new Date(app.last).toLocaleDateString(undefined, {
                  month: "short",
                  day: "numeric",
                })}
              </time>
            </div>
          ))}
        </section>
      )}
      <div>
        <button className="link" onClick={() => navigate("costs")}>
          View monthly cost ledger
        </button>
      </div>
    </>
  );
}
