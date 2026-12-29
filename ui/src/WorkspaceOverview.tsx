import { useEffect, useState } from "react";
import { Heading, Mark, PluginMark, useDashboard } from "./shared";
import { ShellIcon } from "./Shell";
import { dollars } from "./Costs";
import { destinationUrl } from "./Channels";
import { isGitHubCodeMethod } from "./githubCode";
import type { Channel } from "./types";

type Daily = {
  channel: string;
  day: string;
  questions: number;
  requests: number;
  micros: number;
  unpriced: number;
};
type Usage = { today: string; days: Daily[] };
type Period = 1 | 7 | 30;
const dayMs = 86400000;
const metrics = [
  { key: "questions", label: "Questions", icon: "questions" },
  { key: "requests", label: "Model requests", icon: "activity" },
  { key: "micros", label: "Model spend", icon: "costs" },
] as const;

function summarize(report: Usage, period: Period) {
  const totals = Array.from({ length: period * 2 }, () => ({
    questions: 0,
    requests: 0,
    micros: 0,
    unpriced: 0,
  }));
  const channels = new Map<string, { questions: number; last: string }>();
  const recent: Daily[] = [];
  const end = Date.parse(report.today);
  for (const row of report.days) {
    const age = (end - Date.parse(row.day)) / dayMs;
    const day = totals[age];
    if (!day) continue;
    for (const { key } of metrics) day[key] += row[key];
    day.unpriced += row.unpriced;
    if (age >= period) continue;
    recent.push(row);
    const channel = channels.get(row.channel) ?? { questions: 0, last: row.day };
    channel.questions += row.questions;
    if (channel.last < row.day) channel.last = row.day;
    channels.set(row.channel, channel);
  }
  const current = totals.slice(0, period);
  return {
    recent,
    channels,
    current,
    previous: totals.slice(period),
    estimated: current.some((d) => d.unpriced),
  };
}

function Sparkline({ values }: { values: number[] }) {
  if (values.length < 2) return null;
  const peak = Math.max(...values, 1);
  const points = values
    .map((value, i) => 100 - (100 * i) / (values.length - 1) + "," + (38 - (34 * value) / peak))
    .join(" ");
  return (
    <svg aria-hidden="true" className="usage-spark" viewBox="0 0 100 44" preserveAspectRatio="none">
      <polygon points={"100,44 " + points + " 0,44"} fill="currentColor" opacity=".09" />
      <polyline
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinejoin="round"
        strokeLinecap="round"
        vectorEffect="non-scaling-stroke"
        points={points}
      />
    </svg>
  );
}

function dateLabel(date: string, today: string) {
  if (today === date) return "Today";
  if (Date.parse(today) - Date.parse(date) === dayMs) return "Yesterday";
  return new Date(date).toLocaleDateString(undefined, {
    day: "numeric",
    month: "short",
    timeZone: "UTC",
  });
}

function channelHref(channel: Channel, activity = false) {
  return destinationUrl({
    kind: "channel",
    channel: channel.id,
    tab: activity ? "activity" : "general",
  });
}

export function WorkspaceOverview({ activityOnly = false }: { activityOnly?: boolean }) {
  const { settings, session, request, navigate, navigateHref } = useDashboard();
  const [period, setPeriod] = useState<Period>(() => {
    try {
      const saved = sessionStorage.getItem("hoot-report-days");
      return saved === "1" ? 1 : saved === "30" ? 30 : 7;
    } catch {
      return 7;
    }
  });
  const [report, setReport] = useState<Usage>();
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [filter, filterBy] = useState("");
  const [limit, setLimit] = useState(20);
  useEffect(() => {
    const controller = new AbortController();
    request<Usage>("workspace/usage", undefined, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setReport(data);
      })
      .catch(() => {
        if (!controller.signal.aborted) setFailed(true);
      });
    return () => controller.abort();
  }, [request, attempt]);
  const data = report ? summarize(report, period) : undefined;
  const channels = settings.channels ?? [];
  const active = channels.filter((c) => c.active).length;
  const names = new Map(channels.map((c) => [c.id, c]));
  const sorted = [...channels].sort(
    (a, b) =>
      (data?.channels.get(b.id)?.questions ?? 0) - (data?.channels.get(a.id)?.questions ?? 0),
  );
  const apps = settings.plugins?.filter((p) => p.connection != null) ?? [];
  const rows = data?.recent.filter((r) => !filter || filter === r.channel);
  const comparison = period === 1 ? "yesterday" : "prior " + period + " days";
  const changePeriod = (value: Period) => {
    setPeriod(value);
    setLimit(20);
    try {
      sessionStorage.setItem("hoot-report-days", String(value));
    } catch {
      /* Optional preference. */
    }
  };
  return (
    <>
      <div className="between usage-heading">
        <div className="tight">
          <Heading>{activityOnly ? "Recent activity" : "Workspace overview"}</Heading>
          {activityOnly ? (
            <p>Daily totals by channel, in UTC. Open a channel to see its threads.</p>
          ) : (
            <p className="overview-status" data-live={settings.active}>
              {settings.active
                ? channels.length
                  ? "Hoot is live in " + active + " of " + channels.length + " channels"
                  : "Hoot is live"
                : "Hoot is paused"}
            </p>
          )}
        </div>
        <select
          aria-label="Reporting period"
          value={period}
          onChange={(e) => changePeriod(Number(e.target.value) as Period)}
        >
          <option value="1">Today (UTC)</option>
          <option value="7">Last 7 days</option>
          <option value="30">Last 30 days</option>
        </select>
      </div>
      {failed ? (
        <div className="notice between" role="alert">
          Usage data is unavailable.
          <button
            className="button"
            onClick={() => {
              setFailed(false);
              setAttempt((n) => n + 1);
            }}
          >
            Retry
          </button>
        </div>
      ) : (
        !data && <p role="status">Loading usage…</p>
      )}
      {!activityOnly && (
        <>
          {data && (
            <div className="usage-metrics">
              {metrics.map(({ key, label, icon }) => {
                const values = data.current.map((d) => d[key]);
                const value = values.reduce((sum, n) => sum + n, 0);
                const prev = data.previous.reduce((sum, d) => sum + d[key], 0);
                const delta = prev ? ((value - prev) * 100) / prev : 0;
                return (
                  <button
                    type="button"
                    key={key}
                    className={"panel usage-metric metric-" + key}
                    onClick={() => navigate(key === "micros" ? "costs" : "activity")}
                  >
                    <span className="row">
                      <span className="usage-glyph">
                        <ShellIcon name={icon} />
                      </span>
                      {label}
                    </span>
                    <strong>{key === "micros" ? dollars(value) : value.toLocaleString()}</strong>
                    <small>
                      {prev ? (
                        <>
                          <b>
                            {delta > 0 ? "+" : ""}
                            {Number(delta.toFixed(1))}%
                          </b>{" "}
                          vs {comparison}
                        </>
                      ) : value ? (
                        "No prior usage"
                      ) : (
                        "No usage"
                      )}
                    </small>
                    <Sparkline values={values} />
                  </button>
                );
              })}
            </div>
          )}
          <div className="overview-columns">
            <section className="panel">
              <div className="between overview-title">
                <h2>Channels</h2>
                <button className="link" onClick={() => navigateHref("/?channels")}>
                  View all →
                </button>
              </div>
              {!!channels.length && (
                <div className="usage-line usage-labels">
                  <span>Channel</span>
                  <span>Status</span>
                  <span>Questions</span>
                  <span>Last active</span>
                </div>
              )}
              {sorted.slice(0, 5).map((c) => {
                const stats = data?.channels.get(c.id);
                const live = settings.active && c.active;
                return (
                  <button
                    className="usage-line"
                    key={c.id}
                    onClick={() => navigateHref(channelHref(c))}
                  >
                    <span className="row">
                      <span className="usage-glyph">
                        <ShellIcon name="hash" />
                      </span>
                      <strong>{c.name}</strong>
                    </span>
                    <span className="badge directory-state" data-state={live ? "active" : "paused"}>
                      {live ? "Active" : "Paused"}
                    </span>
                    <span>{data ? (stats?.questions ?? 0).toLocaleString() : "—"}</span>
                    <small>{stats && report ? dateLabel(stats.last, report.today) : "—"}</small>
                    <span aria-hidden="true">›</span>
                  </button>
                );
              })}
              <div className="overview-footer">
                <button className="link" onClick={() => navigate("activation")}>
                  {settings.active ? "Manage team replies" : "Review and activate"} →
                </button>
              </div>
            </section>
            <section className="panel">
              <div className="between overview-title">
                <h2>Connections</h2>
                <button className="link" onClick={() => navigate("apps")}>
                  Manage →
                </button>
              </div>
              <button className="overview-service" onClick={() => navigate("activation")}>
                <Mark name="slack" size={22} />
                <strong>Slack</strong>
                <small>{session.team}</small>
                <span aria-hidden="true">›</span>
              </button>
              {apps.slice(0, 3).map((app) => (
                <button
                  className="overview-service"
                  key={app.connection}
                  onClick={() =>
                    isGitHubCodeMethod(app.plugin)
                      ? navigate("app:github_code")
                      : navigateHref("/?connections&connection=connection%3A" + app.connection)
                  }
                >
                  <PluginMark name={app.name} icon={app.icon} size={22} />
                  <strong>{app.name || app.plugin}</strong>
                  <small className="service-connected">Connected</small>
                  <span aria-hidden="true">›</span>
                </button>
              ))}
              <button className="overview-service" onClick={() => navigate("intelligence")}>
                <Mark name="openrouter" size={22} />
                <strong>OpenRouter</strong>
                <small className={settings.openrouter ? "service-connected" : ""}>
                  {settings.openrouter ? "Connected" : "Set up"}
                </small>
                <span aria-hidden="true">›</span>
              </button>
            </section>
          </div>
        </>
      )}
      {data && report && (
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
                View all →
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
                <strong>{channel ? "#" + channel.name : row.channel}</strong>
                <span>
                  {row.questions.toLocaleString()} {row.questions === 1 ? "question" : "questions"}{" "}
                  · {row.requests.toLocaleString()} model{" "}
                  {row.requests === 1 ? "request" : "requests"}
                </span>
                <span>{dollars(row.micros)}</span>
                <small>{dateLabel(row.day, report.today)}</small>
                <span aria-hidden="true">{channel ? "›" : ""}</span>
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
      )}
      {data && (
        <small>
          Days follow UTC and include today.
          {data.estimated ? " Some requests have estimated or missing prices." : ""}
        </small>
      )}
    </>
  );
}
