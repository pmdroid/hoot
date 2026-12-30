import { EventFeed } from "./Activity";
import { RecallReport } from "./RecallReport";
import { useState } from "react";
import {
  useWorkspaceUsage,
  lastActive,
  PeriodPicker,
  ChannelLabels,
  ChannelCells,
} from "./WorkspaceUsage";
import { Heading, Mark, PluginMark, useDashboard } from "./shared";
import {
  ArrowRight,
  ArrowUpRight,
  ArrowDownRight,
  ChevronRight,
  Coins,
  Hash,
  MessageSquareText,
  Users,
  Activity,
} from "lucide-react";
import { dollars } from "./Costs";
import { destinationUrl } from "./Channels";
import { isGitHubCodeMethod } from "./githubCode";
import type { Channel } from "./types";

const metrics = [
  { key: "questions", label: "Questions asked", icon: MessageSquareText },
  { key: "requests", label: "Model requests", icon: Activity },
  { key: "micros", label: "Model spend", icon: Coins },
] as const;

function Sparkline({ values, name }: { values: number[]; name: string }) {
  if (values.length < 2) return null;
  const peak = Math.max(...values, 1);
  const step = 128 / (values.length - 1);
  const points = values
    .slice()
    .reverse()
    .map((value) => 44 - (38 * value) / peak);
  const path = points.reduce((line, y, i) => {
    if (!i) return "M0 " + y;
    const mid = (i - 0.5) * step;
    return line + ` C${mid} ${points[i - 1]} ${mid} ${y} ${i * step} ${y}`;
  }, "");
  return (
    <svg aria-hidden="true" className="usage-spark" viewBox="0 0 128 52" preserveAspectRatio="none">
      <defs>
        <linearGradient id={"fill-" + name} x1="0" x2="0" y1="0" y2="1">
          <stop stopColor="currentColor" stopOpacity=".24" />
          <stop offset="1" stopColor="currentColor" stopOpacity="0" />
        </linearGradient>
      </defs>
      <path d={path + " V52 H0 Z"} fill={`url(#fill-${name})`} />
      <path
        d={path}
        stroke="currentColor"
        strokeWidth="2.2"
        strokeLinecap="round"
        fill="none"
        vectorEffect="non-scaling-stroke"
      />
    </svg>
  );
}

export function channelHref(channel: Channel, activity = false) {
  return destinationUrl({
    kind: "channel",
    channel: channel.id,
    tab: activity ? "activity" : "general",
  });
}

export type Metric = (typeof metrics)[number]["key"];
export function UsageMetrics({
  usage,
  selected,
  onSelect,
}: {
  usage: ReturnType<typeof useWorkspaceUsage>;
  selected?: Metric;
  onSelect: (metric: Metric) => void;
}) {
  const { data, period, report } = usage;
  const comparison = period === 1 ? "yesterday" : period === 7 ? "last week" : "prior 30 days";
  return (
    data && (
      <div className="usage-metrics">
        {metrics.map(({ key, label, icon }) => {
          const people = key === "requests" ? report?.activity : undefined;
          const Icon = people ? Users : icon;
          const history = people && usage.since && usage.windowStats;
          const values = history
            ? data.current
                .slice(0, usage.coverage)
                .map((_, age) => report?.insights?.daily?.[age] ?? 0)
            : (people?.hourly ?? data.current.map((d) => d[key]));
          const value = history
            ? (history.total?.users ?? 0)
            : (people?.users ?? values.reduce((sum, n) => sum + n, 0));
          const prev = history
            ? (history.total?.previous ?? 0)
            : data.previous.reduce((sum, d) => sum + d[key], 0);
          const delta = prev ? ((value - prev) * 100) / prev : 0;
          const Change = delta >= 0 ? ArrowUpRight : ArrowDownRight;
          return (
            <button
              type="button"
              key={key}
              className={"panel usage-metric metric-" + key}
              aria-pressed={selected === undefined ? undefined : selected === key}
              onClick={() => onSelect(key)}
            >
              <span className="row">
                <span className="usage-glyph">
                  <Icon size={18} />
                </span>
                {people ? "Active users" : label}
              </span>
              <strong>{key === "micros" ? dollars(value) : value.toLocaleString()}</strong>
              <small>
                {people && !history ? (
                  "Last 24 hours"
                ) : history && usage.coverage < period * 2 ? (
                  "Since " + usage.since
                ) : prev ? (
                  <>
                    <b data-positive={delta >= 0}>
                      <Change size={14} />
                      {Number(Math.abs(delta).toFixed(1))}%
                    </b>
                    vs {comparison}
                  </>
                ) : value ? (
                  "No prior usage"
                ) : (
                  "No usage"
                )}
              </small>
              <Sparkline values={values} name={key} />
            </button>
          );
        })}
      </div>
    )
  );
}

export function WorkspaceOverview({ onLatest }: { onLatest?: () => void }) {
  const activityOnly = !!onLatest;
  const { settings, request, navigate, navigateHref } = useDashboard();
  const usage = useWorkspaceUsage(request);
  const { data, report, period, changePeriod, failed, retry } = usage;
  const [filter, filterBy] = useState("");
  const [limit, setLimit] = useState(20);
  const channels = settings.channels ?? [];
  const active = channels.filter((c) => c.active).length;
  const names = new Map(channels.map((c) => [c.id, c]));
  const sorted = [...channels].sort(
    (a, b) =>
      (data?.channels.get(b.id)?.questions ?? 0) - (data?.channels.get(a.id)?.questions ?? 0),
  );
  const apps = settings.plugins?.filter((p) => p.connection != null) ?? [];
  const rows = data?.recent
    .filter((r) => !filter || filter === r.channel)
    .sort((a, b) => {
      if (a.day !== b.day) return b.day.localeCompare(a.day);
      const last = report?.activity?.last;
      return (last?.[b.channel] ?? "").localeCompare(last?.[a.channel] ?? "");
    });
  return (
    <>
      <div className="usage-heading">
        <Heading>{activityOnly ? "Recent activity" : "Workspace overview"}</Heading>
        {activityOnly ? (
          <p>
            Daily totals by channel, in UTC.{" "}
            <button className="link" onClick={onLatest}>
              Latest events
            </button>
          </p>
        ) : (
          <p
            className="overview-status"
            role="status"
            data-live={settings.active && (active > 0 || !channels.length)}
          >
            {settings.active
              ? channels.length
                ? active
                  ? "Hoot is live in " + active + " of " + channels.length + " channels"
                  : "All channels are paused"
                : "Hoot is live"
              : "Hoot is paused across your workspace"}
          </p>
        )}
        <PeriodPicker
          period={period}
          onChange={(value) => {
            changePeriod(value);
            setLimit(20);
          }}
        />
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
      {!activityOnly && (
        <>
          <UsageMetrics usage={usage} onSelect={(key) => navigateHref("/?usage&metric=" + key)} />
          <div className="overview-columns">
            <section className="panel">
              <div className="between overview-title">
                <h2>Channels</h2>
                <button className="link" onClick={() => navigateHref("/?channels")}>
                  View all <ArrowRight size={15} />
                </button>
              </div>
              {!!channels.length && <ChannelLabels />}
              {sorted.slice(0, 5).map((c) => {
                const live = settings.active && c.active;
                return (
                  <button
                    className="usage-line"
                    key={c.id}
                    onClick={() => navigateHref(channelHref(c))}
                  >
                    <ChannelCells channel={c} state={live ? "Active" : "Paused"} usage={usage} />
                  </button>
                );
              })}
              {!channels.length && <p className="overview-footer">No configured channels.</p>}
            </section>
            <section className="panel">
              <div className="between overview-title">
                <h2>Connections</h2>
                <button className="link" onClick={() => navigate("apps")}>
                  Manage <ArrowRight size={15} />
                </button>
              </div>
              {apps.slice(0, 4).map((app) => (
                <button
                  className="overview-service"
                  key={app.connection}
                  onClick={() =>
                    isGitHubCodeMethod(app.plugin)
                      ? navigate(`app:${app.plugin}`)
                      : navigateHref("/?connections&connection=connection%3A" + app.connection)
                  }
                >
                  <PluginMark name={app.name} icon={app.icon} size={23} />
                  <strong>{app.name || app.plugin}</strong>
                  <small className="service-connected">Connected</small>
                  <ChevronRight size={16} />
                </button>
              ))}
              <button className="overview-service" onClick={() => navigate("openrouter")}>
                <Mark name="openrouter" size={23} />
                <strong>OpenRouter</strong>
                <small className={settings.openrouter ? "service-connected" : ""}>
                  {settings.openrouter ? "Connected" : "Set up"}
                </small>
                <ChevronRight size={16} />
              </button>
              {apps.length < 4 && (
                <button className="overview-service" onClick={() => navigate("activation")}>
                  <Mark name="slack" size={23} />
                  <strong>Slack</strong>
                  <small className="service-connected">Connected</small>
                  <ChevronRight size={16} />
                </button>
              )}
              {apps.length < 3 && (
                <button className="overview-service link" onClick={() => navigate("apps")}>
                  Browse available apps <ArrowRight size={15} />
                </button>
              )}
            </section>
          </div>
        </>
      )}
      {activityOnly && <RecallReport period={period} channel={filter} />}
      {!activityOnly && report?.insights ? (
        <EventFeed compact />
      ) : (
        data &&
        report && (
          <section className="panel usage-history">
            <div className="between overview-title">
              <h2>{activityOnly ? "Channel usage" : "Recent activity"}</h2>
              {activityOnly ? (
                <select
                  aria-label="Filter by channel"
                  value={filter}
                  onChange={(e) => {
                    filterBy(e.target.value);
                    setLimit(20);
                  }}
                >
                  <option value="">All channels</option>
                  {channels.map((c) => (
                    <option key={c.id} value={c.id}>
                      #{c.name}
                    </option>
                  ))}
                </select>
              ) : (
                <button className="link" onClick={() => navigate("activity")}>
                  View all <ArrowRight size={15} />
                </button>
              )}
            </div>
            {rows?.slice(0, activityOnly ? limit : 3).map((row) => {
              const channel = names.get(row.channel);
              return (
                <button
                  key={row.channel + ":" + row.day}
                  className="usage-event"
                  disabled={!channel}
                  onClick={() => channel && navigateHref(channelHref(channel, true))}
                >
                  <span className="usage-glyph">
                    <Hash size={17} />
                  </span>
                  <span className="grow">
                    <strong>
                      {row.questions.toLocaleString()}{" "}
                      {row.questions === 1 ? "question" : "questions"} ·{" "}
                      {row.requests.toLocaleString()} model{" "}
                      {row.requests === 1 ? "request" : "requests"}
                    </strong>
                    <span>
                      #{channel?.name ?? row.channel} · {dollars(row.micros)} spent
                    </span>
                  </span>
                  <small>{lastActive(report, row.channel, row.day)}</small>
                  {channel && <ChevronRight size={16} />}
                </button>
              );
            })}
            {!rows?.length && <p className="overview-footer">No usage in this period.</p>}
            {activityOnly && rows && rows.length > limit && (
              <div className="overview-footer">
                <button className="link" onClick={() => setLimit(limit + 20)}>
                  Show more
                </button>
              </div>
            )}
          </section>
        )
      )}
      {data?.estimated && <small>Some requests have estimated or missing prices.</small>}
    </>
  );
}
