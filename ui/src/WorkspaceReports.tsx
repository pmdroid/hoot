import { useEffect, useState } from "react";
import { useLocation, useNavigate } from "react-router";
import {
  CheckCircle,
  ChevronRight,
  Clock,
  MessageSquareText,
  Eye,
  MousePointerClick,
  MessagesSquare,
  AtSign,
} from "lucide-react";
import { budgetOptions, dollars, useCosts } from "./Costs";
import { Heading, Notice, useDashboard } from "./shared";
import { UsageMetrics, WorkspaceOverview, channelHref, type Metric } from "./WorkspaceOverview";
import { ChannelName, elapsed, PeriodPicker, useWorkspaceUsage } from "./WorkspaceUsage";

const categories = {
  mention: ["Mention", AtSign],
  scheduled: ["Scheduled run", Clock],
  watch: ["Event watch", Eye],
  approval: ["Approval", CheckCircle],
  button: ["Button action", MousePointerClick],
  ambient: ["Channel message", MessageSquareText],
  follow_up: ["Follow-up", MessagesSquare],
} as const;
const statuses = {
  complete: "Completed",
  waiting: "In progress",
  waiting_approval: "Awaiting approval",
  uncertain: "Outcome unknown",
  cancelled: "Cancelled",
  failed: "Failed",
};
type Feed = {
  as_of: string;
  events: {
    channel: string;
    started_at: string;
    category: keyof typeof categories;
    status: keyof typeof statuses;
  }[];
};

export function RecentActivity() {
  const route = useNavigate();
  const daily = new URLSearchParams(useLocation().search).has("daily");
  return daily ? (
    <WorkspaceOverview onLatest={() => void route("/?activity")} />
  ) : (
    <LatestEvents onDaily={() => void route("/?activity&daily")} />
  );
}

function LatestEvents({ onDaily }: { onDaily: () => void }) {
  const { settings, request, navigateHref } = useDashboard();
  const [feed, setFeed] = useState<Feed>();
  const [error, setError] = useState<unknown>();
  const [attempt, retry] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    request<Feed>("workspace/activity", undefined, controller.signal)
      .then((result) => {
        if (!controller.signal.aborted) setFeed(result);
      })
      .catch((e) => {
        if (!controller.signal.aborted) setError(e);
      });
    return () => controller.abort();
  }, [request, attempt]);
  const channels = new Map(settings.channels?.map((c) => [c.id, c]));
  return (
    <>
      <div className="report-heading between">
        <div>
          <Heading>Recent activity</Heading>
          <p>Latest events from your Slack channels.</p>
        </div>
      </div>
      <section className="panel" aria-label="Latest events">
        {error ? (
          <div className="overview-footer">
            <Notice error={error} />
            <button
              className="button"
              onClick={() => {
                setError(undefined);
                retry(attempt + 1);
              }}
            >
              Retry
            </button>
          </div>
        ) : !feed ? (
          <p className="overview-footer" role="status">
            Loading activity…
          </p>
        ) : !feed.events.length ? (
          <p className="overview-footer">No recent events in channels you can access.</p>
        ) : (
          feed.events.map((event, index) => {
            const channel = channels.get(event.channel);
            const [title, Icon] = categories[event.category];
            return (
              <button
                className="usage-event"
                key={index}
                disabled={!channel}
                onClick={() => channel && navigateHref(channelHref(channel, true))}
              >
                <span className="usage-glyph">
                  <Icon size={19} />
                </span>
                <span className="grow">
                  <strong>{title}</strong>
                  <span>
                    #{channel?.name ?? event.channel} · {statuses[event.status]}
                  </span>
                </span>
                <small>{elapsed(feed.as_of, event.started_at)}</small>
                {channel && <ChevronRight size={16} />}
              </button>
            );
          })
        )}
      </section>
      <div>
        <button className="link" onClick={onDaily}>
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
          const count = people ? (people.by_channel?.[c.id] ?? 0) : (stats?.[selected] ?? 0);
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
                {!data || (people && !people.by_channel) ? "—" : formatted}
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
          {people && "Active users cover the last 24 hours. "}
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
      <div>
        <button className="link" onClick={() => navigate("costs")}>
          View monthly cost ledger
        </button>
      </div>
    </>
  );
}
