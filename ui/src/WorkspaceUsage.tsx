import { useState, useEffect, useMemo } from "react";
import { CalendarDays, ChevronDown, ChevronRight, Hash, LockKeyhole } from "lucide-react";
import type { Request, Channel } from "./types";

type Daily = {
  channel: string;
  day: string;
  questions: number;
  requests: number;
  micros: number;
  unpriced: number;
};
type Usage = {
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
  const channels = new Map<
    string,
    { questions: number; requests: number; micros: number; last: string }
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
    const channel = channels.get(row.channel) ?? {
      questions: 0,
      requests: 0,
      micros: 0,
      last: row.day,
    };
    channel.questions += row.questions;
    channel.requests += row.requests;
    channel.micros += row.micros;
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

export function lastActive(report: Usage, channel: string, day: string) {
  const time = report.activity?.last[channel];
  if (!time || !report.activity || Math.floor(Date.parse(time) / dayMs) !== Date.parse(day) / dayMs)
    return dateLabel(day, report.today);
  return elapsed(report.activity.as_of, time);
}
export function elapsed(asOf: string, time: string) {
  const minutes = Math.floor((Date.parse(asOf) - Date.parse(time)) / 60000);
  if (minutes >= 1440) return dateLabel(time.slice(0, 10), asOf.slice(0, 10));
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
  return { period, changePeriod, data, report, failed, retry };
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
          <span>{usage.data ? (stats?.questions ?? 0).toLocaleString() : "—"}</span>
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
