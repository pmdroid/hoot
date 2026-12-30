import { useEffect, useState } from "react";
import {
  ArrowRight,
  ChevronRight,
  Clock,
  Eye,
  MousePointerClick,
  MessagesSquare,
  AtSign,
  CheckCircle,
  MessageSquareText,
} from "lucide-react";
import type { ChannelPlugin } from "./types";
import { isGitHubCodeMethod } from "./githubCode";
import { appName } from "./appPresentation";
import { PluginMark, Notice, useDashboard, names } from "./shared";
import { destinationUrl } from "./Channels";
import { elapsed, durationLabel } from "./WorkspaceUsage";

const categories = {
  mention: ["Mention", AtSign],
  scheduled: ["Scheduled run", Clock],
  watch: ["Event watch", Eye],
  approval: ["Approval", CheckCircle],
  button: ["Button action", MousePointerClick],
  ambient: ["Channel message", MessageSquareText],
  follow_up: ["Follow-up", MessagesSquare],
} as const;
const statuses: Record<string, string> = {
  complete: "Completed",
  waiting: "In progress",
  waiting_approval: "Awaiting approval",
  uncertain: "Outcome unknown",
  cancelled: "Cancelled",
  failed: "Failed",
};
export type AppAction = { app: string; kind: string; outcome: string; display?: string };
export type RunEvent = {
  action?: AppAction | null;
  category?: string;
  status?: string;
  duration_ms?: number | null;
};
type Feed = { as_of: string; events: (RunEvent & { channel: string; started_at: string })[] };

const labels: Record<string, string> = {
  pull_request: "Looked up pull requests",
  issues: "Looked up issues",
  logs: "Checked logs",
  metrics: "Checked metrics",
  repository: "Queried a repository",
  search: "Searched records",
  read: "Looked up information",
  write: "Requested a change",
};

export function serviceName(id: string, plugins?: ChannelPlugin[]) {
  return (
    plugins?.find((p) => p.plugin === id)?.name ||
    (id === "mcp" || id.startsWith("mcp:")
      ? "MCP connection"
      : isGitHubCodeMethod(id)
        ? "GitHub Code"
        : Object.hasOwn(names, id)
          ? names[id as keyof typeof names]
          : appName(id))
  );
}

function actionTitle(action: AppAction) {
  const { outcome, kind } = action;
  if (outcome === "drafted") return "Prepared a draft";
  if (outcome === "uncertain") return "Could not confirm the change";
  if (outcome === "skipped") return "Skipped an operation";
  if (outcome === "rejected") return "Operation declined";
  if (outcome === "unavailable" || outcome === "error")
    return kind === "write" ? "Change failed" : "Lookup failed";
  if (outcome === "empty") return "Found no matches";
  if (outcome === "partial") return "Returned partial results";
  return labels[kind] ?? "Used an app";
}

export function EventSummary({
  event,
  channel,
  plugins,
}: {
  event: RunEvent;
  channel?: string;
  plugins?: ChannelPlugin[];
}) {
  const [category, Icon] = categories[event.category as keyof typeof categories] ?? [
    "Request",
    MessageSquareText,
  ];
  const action = event.action;
  const service = action && (action.display || serviceName(action.app, plugins));
  const icon = plugins?.find((p) => p.plugin === action?.app)?.icon;
  const status =
    action && event.status === "complete"
      ? "Run completed"
      : event.status && (statuses[event.status] ?? event.status);
  return (
    <>
      {service ? (
        <PluginMark name={service} icon={icon} size={23} />
      ) : (
        <span className="usage-glyph">
          <Icon size={19} />
        </span>
      )}
      <span className="grow">
        <strong>{action ? actionTitle(action) : category}</strong>
        <span>
          {[
            channel && "#" + channel,
            service,
            status,
            event.duration_ms != null && durationLabel(event.duration_ms),
          ]
            .filter(Boolean)
            .join(" · ")}
        </span>
      </span>
    </>
  );
}

export function EventFeed({ compact = false }: { compact?: boolean }) {
  const { settings, request, navigate, navigateHref } = useDashboard();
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
    <section className="panel usage-history" aria-label="Latest events">
      {compact && (
        <div className="between overview-title">
          <h2>Recent activity</h2>
          <button className="link" onClick={() => navigate("activity")}>
            View all <ArrowRight size={15} />
          </button>
        </div>
      )}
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
        feed.events.slice(0, compact ? 3 : undefined).map((event, index) => {
          const channel = channels.get(event.channel);
          return (
            <button
              className="usage-event"
              key={index}
              disabled={!channel}
              onClick={() =>
                channel &&
                navigateHref(
                  destinationUrl({ kind: "channel", channel: channel.id, tab: "activity" }),
                )
              }
            >
              <EventSummary
                event={event}
                channel={channel?.name ?? event.channel}
                plugins={settings.plugins}
              />
              <small>{elapsed(feed.as_of, event.started_at)}</small>
              {channel && <ChevronRight size={16} />}
            </button>
          );
        })
      )}
    </section>
  );
}
