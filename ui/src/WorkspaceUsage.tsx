import { useState, useEffect, useMemo } from "react";
import { CalendarDays, ChevronDown, ChevronRight, Hash, LockKeyhole } from "lucide-react";
import { connectionProviderId } from "./githubCode";
import type { Request, Channel } from "./types";

type Daily = {
  channel: string;
  day: string;
  questions: number;
  requests: number;
  micros: number;
  unpriced: number;
};
type Performance = {
  users: number;
  previous: number;
  runs: number;
  successes: number;
  average_ms: number | null;
  last: string | null;
};
type AppUsage = { calls: number; errors: number; last: string; display?: string };
// Connection management presents all sign-in methods for the same code
// provider in one row. Combine counts before computing its error rate.
function byConnection(apps: Record<string, AppUsage>) {
  const grouped = new Map<string, AppUsage>();
  for (const [id, stats] of Object.entries(apps)) {
    const key = connectionProviderId(id);
    const prior = grouped.get(key);
    grouped.set(
      key,
      prior
        ? {
            calls: prior.calls + stats.calls,
            errors: prior.errors + stats.errors,
            last: Date.parse(prior.last) > Date.parse(stats.last) ? prior.last : stats.last,
          }
        : stats,
    );
  }
  return Object.fromEntries(grouped);
}

type Insights = {
  since: string | null;
  daily: Record<string, number> | null;
  periods: Record<
    Period,
    {
      total: Performance | null;
      channels: Record<string, Performance>;
      apps: Record<string, AppUsage>;
    }
  >;
};
export function durationLabel(ms: number) {
  if (ms < 1000) return ms.toLocaleString() + " ms";
  return ms < 60000
    ? Number((ms / 1000).toFixed(1)) + " s"
    : Number((ms / 60000).toFixed(1)) + " min";
}
export function rate(count: number, total: number) {
  return total ? Number(((100 * count) / total).toFixed(1)) + "%" : "—";
}
type Usage = {
  insights?: Insights;
  today: string;
  days: Daily[];
  activity?: {
    by_channel?: Record<string, number>;
    users: number;
    hourly: number[];
    last: Record<string, string>;
    as_of: string;
  };
};
type Period = 1 | 7 | 30;
const dayMs = 86400000;
function summarize(report: Usage, period: Period) {
  const totals = Array.from({ length: period * 2 }, () => ({
    questions: 0,
    requests: 0,
    micros: 0,
    unpriced: 0,
  }));
  const trends = new Map<string, number[]>();
  const channels = new Map<
    string,
    { questions: number; requests: number; micros: number; unpriced: number; last: string }
  >();
  const recent: Daily[] = [];
  const end = Date.parse(report.today);
  for (const row of report.days) {
    const age = (end - Date.parse(row.day)) / dayMs;
    const day = totals[age];
    if (!day) continue;
    day.questions += row.questions;
    day.requests += row.requests;
    day.micros += row.micros;
    day.unpriced += row.unpriced;
    if (age >= period) continue;
    recent.push(row);
    const trend = trends.get(row.channel) ?? Array<number>(period).fill(0);
    trend[period - 1 - age] += row.questions;
    trends.set(row.channel, trend);
    const channel = channels.get(row.channel) ?? {
      questions: 0,
      requests: 0,
      micros: 0,
      unpriced: 0,
      last: row.day,
    };
    channel.questions += row.questions;
    channel.requests += row.requests;
    channel.micros += row.micros;
    channel.unpriced += row.unpriced;
    if (channel.last < row.day) channel.last = row.day;
    channels.set(row.channel, channel);
  }
  const current = totals.slice(0, period);
  return {
    trends,
    recent,
    channels,
    current,
    previous: totals.slice(period),
    estimated: current.some((d) => d.unpriced),
  };
}

export function lastActive(report: Usage, channel: string, day: string) {
  const time = report.activity?.last[channel];
  if (!time || !report.activity || Math.floor(Date.parse(time) / dayMs) !== Date.parse(day) / dayMs)
    return dateLabel(day, report.today);
  return elapsed(report.activity.as_of, time);
}
function utcDay(time: string) {
  return new Date(time).toISOString().slice(0, 10);
}
export function elapsed(asOf: string, time: string) {
  const minutes = Math.floor((Date.parse(asOf) - Date.parse(time)) / 60000);
  if (minutes >= 1440) return dateLabel(utcDay(time), utcDay(asOf));
  if (minutes < 1) return "Just now";
  return minutes < 60 ? minutes + " min ago" : Math.floor(minutes / 60) + " hr ago";
}

const periods = { 1: "Today (UTC)", 7: "Last 7 days", 30: "Last 30 days" };
export function PeriodPicker({
  period,
  onChange,
}: {
  period: Period;
  onChange: (value: Period) => void;
}) {
  return (
    <label className="usage-period row">
      <CalendarDays size={16} />
      {periods[period]}
      <ChevronDown size={15} />
      <select
        aria-label="Reporting period"
        value={period}
        onChange={(e) => onChange(Number(e.target.value) as Period)}
      >
        {Object.entries(periods).map(([key, label]) => (
          <option key={key} value={key}>
            {label}
          </option>
        ))}
      </select>
    </label>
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

export function useWorkspaceUsage(request?: Request) {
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
  useEffect(() => {
    if (!request) return;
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
  const data = useMemo(
    () => (report && request ? summarize(report, period) : undefined),
    [report, period, request],
  );
  const changePeriod = (value: Period) => {
    setPeriod(value);
    try {
      sessionStorage.setItem("hoot-report-days", String(value));
    } catch {
      /* Optional preference. */
    }
  };

  function retry() {
    setFailed(false);
    setAttempt((n) => n + 1);
  }
  const insights = report?.insights;
  const selected = insights?.periods[period];
  const windowStats = useMemo(
    () => selected && { ...selected, apps: byConnection(selected.apps) },
    [selected],
  );
  const since = insights?.since ? utcDay(insights.since) : undefined;
  const coverage = since && report ? 1 + (Date.parse(report.today) - Date.parse(since)) / dayMs : 0;
  return { period, changePeriod, data, report, failed, retry, windowStats, coverage, since };
}

export function ChannelLabels({ stats = true }: { stats?: boolean }) {
  return (
    <div className="usage-line usage-labels">
      <span>Channel</span>
      <span>Status</span>
      {stats && (
        <>
          <span>Questions</span>
          <span>Last active</span>
        </>
      )}
    </div>
  );
}

export function ChannelTrend({ values }: { values?: number[] }) {
  if (!values || values.length < 2 || !values.some(Boolean)) return null;
  const peak = Math.max(...values);
  return (
    <svg
      className="channel-trend"
      role="img"
      aria-label={"Daily questions: " + values.join(", ")}
      viewBox="0 0 68 22"
      preserveAspectRatio="none"
    >
      <polyline
        stroke="currentColor"
        strokeWidth="1.8"
        fill="none"
        strokeLinejoin="round"
        points={values
          .map((v, i) => 1 + (66 * i) / (values.length - 1) + "," + (20 - (18 * v) / peak))
          .join(" ")}
      />
    </svg>
  );
}

export function ChannelCells({
  channel,
  state,
  locked,
  usage,
}: {
  channel: Channel;
  state: string;
  locked?: boolean;
  usage?: ReturnType<typeof useWorkspaceUsage>;
}) {
  const stats = usage?.data?.channels.get(channel.id);
  return (
    <>
      <span className="row">
        <span className="usage-glyph">
          <Hash size={17} />
        </span>
        <strong>{channel.name}</strong>
        {locked && (
          <span title="Locked fields">
            <LockKeyhole size={14} aria-label="Locked fields" />
          </span>
        )}
      </span>
      <span className="usage-status" data-state={state.toLowerCase()}>
        {state}
      </span>
      {usage && (
        <>
          <span className="question-trend">
            {usage.data ? (stats?.questions ?? 0).toLocaleString() : "—"}
            <ChannelTrend values={usage.data?.trends.get(channel.id)} />
          </span>
          <small>
            {stats && usage.report ? lastActive(usage.report, channel.id, stats.last) : "—"}
          </small>
        </>
      )}
      <ChevronRight size={16} />
    </>
  );
}

export function ChannelName({ name }: { name: string }) {
  return (
    <span className="row report-channel">
      <span className="usage-glyph">
        <Hash size={17} />
      </span>
      <strong>{name}</strong>
    </span>
  );
}
