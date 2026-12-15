import { createContext, useContext, useEffect, useRef } from "react";
import type { ReactNode } from "react";
import { ApiError } from "./api";
import type { Dashboard, Member, Provider, Source } from "./types";

export const DashboardContext = createContext<Dashboard | null>(null);
export function useDashboard() {
  const value = useContext(DashboardContext);
  if (!value) throw new Error("Dashboard context is missing");
  return value;
}

export const names = {
  slack: "Slack",
  openrouter: "OpenRouter",
  sentry: "Sentry",
  linear: "Linear",
  github: "GitHub",
  datadog: "Datadog",
};
export function sourceName(s: Source) {
  if (s.project === "*") return "All accessible Sentry projects and environments";
  return s.org + " / " + s.project + " · " + s.environment;
}
export function Mark({ name, size = 32 }: { name: string; size?: number }) {
  if (name === "github")
    return (
      <svg width={size} height={size} viewBox="0 0 32 32" aria-hidden="true">
        <rect width="32" height="32" rx="9" fill="#211c38" />
        <g stroke="white" strokeWidth="2" fill="none">
          <circle cx="10" cy="8" r="2.5" />
          <circle cx="10" cy="24" r="2.5" />
          <circle cx="22" cy="8" r="2.5" />
          <path d="M10 11v10m12-10v1q0 5-6 5t-6 4" />
        </g>
      </svg>
    );
  if (name === "apps")
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 32 32"
        fill="none"
        stroke="#8769e7"
        strokeWidth="2.4"
        aria-hidden="true"
      >
        <rect x="4" y="4" width="10" height="10" rx="3" />
        <rect x="18" y="4" width="10" height="10" rx="3" />
        <rect x="4" y="18" width="10" height="10" rx="3" />
        <path d="M18 23h10m-5-5v10" />
      </svg>
    );
  if (name === "linear" || name === "datadog")
    return (
      <svg aria-hidden="true" width={size} height={size} viewBox="0 0 32 32">
        <rect width="32" height="32" rx="9" fill={name === "linear" ? "#525bc8" : "#7035a3"} />
        <path
          stroke="white"
          strokeWidth="2.2"
          strokeLinecap="round"
          fill="none"
          d={
            name === "linear"
              ? "M9 13l10 10M8 18l6 6M13 9l10 10M18 8l6 6"
              : "M5 17h5l4-9 4 16 4-10 2 3h3"
          }
        />
      </svg>
    );
  return <img src={"/assets/" + name + ".png"} alt="" width={size} height={size} />;
}
function PixelMark({ data, size }: { data: string; size: number }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const ctx = canvas.current?.getContext("2d");
    if (!ctx) return;
    const pixels = Uint8ClampedArray.from(atob(data), (c) => c.charCodeAt(0));
    ctx.putImageData(new ImageData(pixels, 64, 64), 0, 0);
  }, [data]);
  return (
    <canvas
      aria-hidden="true"
      width={64}
      height={64}
      ref={canvas}
      style={{ width: size, height: size, verticalAlign: "middle" }}
    />
  );
}
/** Render a single path. Never mount plugin markup or load a third-party URL. */
export function PluginMark({
  icon,
  name,
  size = 32,
}: {
  icon?: import("./setup").PluginIcon | null;
  name?: string;
  size?: number;
}) {
  if (typeof icon === "string" && icon.length === 21848 && /^[A-Za-z0-9+/]+==$/.test(icon)) {
    return <PixelMark data={icon} size={size} />;
  }
  if (
    !icon ||
    typeof icon === "string" ||
    typeof icon.path !== "string" ||
    icon.path.length > 4096 ||
    !/^[Mm][0-9MmLlHhVvCcSsQqTtAaZz., +-]+$/.test(icon.path) ||
    !/[0-9]/.test(icon.path) ||
    typeof icon.color !== "string" ||
    !/^#[0-9a-fA-F]{6}$/.test(icon.color)
  ) {
    return name ? <Monogram name={name} size={size} /> : null;
  }
  return (
    <svg
      aria-hidden="true"
      width={size}
      height={size}
      viewBox="0 0 24 24"
      style={{ verticalAlign: "middle" }}
    >
      <path d={icon.path} fill={icon.color} />
    </svg>
  );
}

export function Monogram({ name, size = 32 }: { name: string; size?: number }) {
  const letter = [...name.trim()][0]?.toUpperCase() ?? "?";
  return (
    <span
      className="monogram"
      aria-hidden="true"
      style={{ width: size, height: size, fontSize: Math.round(size * 0.45) }}
    >
      {letter}
    </span>
  );
}
export function Brand() {
  return (
    <div className="row brand">
      <Mark name="owl" size={41} />
      Hoot
    </div>
  );
}
export function Heading({ children }: { children: string }) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    document.title = children + " · Hoot";
    heading.current?.focus({ preventScroll: true });
    window.scrollTo(0, 0);
  }, [children]);
  return (
    <h1 ref={heading} tabIndex={-1}>
      {children}
    </h1>
  );
}
export function Guide({ provider }: { provider?: Provider | "slack" }) {
  const label = provider ? names[provider] + " setup guide" : "Setup guides";
  return (
    <a
      className="guide-link"
      aria-label={label + " (opens in a new tab)"}
      href={"/docs/" + (provider ?? "installation")}
      target="_blank"
      rel="noopener noreferrer"
    >
      {label}{" "}
      <svg
        aria-hidden="true"
        width="12"
        height="12"
        viewBox="0 0 12 12"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        <path d="M2 10 10 2M3 2h7v7" />
      </svg>
    </a>
  );
}
export function Person({ user, caption }: { user: Member; caption?: string }) {
  const name = user.name || user.actor;
  const initials = name
    .trim()
    .split(/\s+/)
    .slice(0, 2)
    .map((s) => s[0])
    .join("");
  return (
    <div className="row grow">
      <span className="initials" aria-hidden="true">
        {initials}
      </span>
      <div className="tight grow">
        <strong>{name}</strong>
        <small>{caption || user.actor}</small>
      </div>
    </div>
  );
}
export function Badge({ on = false, children }: { on?: boolean; children: ReactNode }) {
  return <span className={on ? "badge on" : "badge"}>{children}</span>;
}
export function Notice({
  error,
  message,
  good = false,
}: {
  error?: unknown;
  message?: string;
  good?: boolean;
}) {
  if (error) {
    const status = error instanceof ApiError ? error.status : 0;
    return (
      <div className="notice error" role="alert">
        {error instanceof ApiError
          ? error.message
          : "Lost connection to Hoot. Reload to confirm the latest settings."}
        {(status === 401 || status === 403) && <a href="/auth/slack">Sign in again</a>}
        {(status === 409 || !status) && <a href="/">Reload workspace</a>}
      </div>
    );
  }
  return message ? (
    <div className={good ? "notice good" : "notice"} role="status">
      {message}
    </div>
  ) : null;
}

export function Preview() {
  const {
    settings: { sentry, linear, datadog, github },
  } = useDashboard();
  const scope =
    sentry && sentry.project !== "*" ? " in " + sentry.project + " · " + sentry.environment : "";
  const messages =
    !sentry && github
      ? [
          ["Alex", "@Hoot is PR 42 ready?"],
          ["Hoot", "The build passed, but the integration test failed."],
          ["Sam", "What changed?"],
          ["Hoot", "The PR updates checkout validation."],
        ]
      : !sentry && linear
        ? [
            ["Alex", "@Hoot linear ENG-42"],
            ["Hoot", "ENG-42 · Checkout timeout is in progress."],
            ["Sam", "Is it finished?"],
            ["Hoot", "No. Linear still shows In Progress."],
          ]
        : !sentry && datadog
          ? [
              ["Alex", "@Hoot datadog"],
              ["Hoot", "The checkout monitor is in Alert."],
              ["Sam", "Does that cover the last hour?"],
              ["Hoot", "That is its current state only."],
            ]
          : [
              ["Alex", "@Hoot sentry 30m"],
              ["Hoot", "Sentry recorded a timeout" + scope + " in the last 30 minutes."],
              ["Sam", "How many times did it happen?"],
              ["Hoot", "Sentry counted seven occurrences in that window."],
            ];
  return (
    <aside className="panel preview stack">
      <div className="row">
        <Mark name="slack" size={21} />
        <strong>Shared Slack thread</strong>
        <Badge>Example</Badge>
      </div>
      {messages.map(([who, text], i) => (
        <div key={i} className={i === 0 ? "row divider" : "row"}>
          {who === "Hoot" ? (
            <div className="app">
              <Mark name="owl" size={28} />
            </div>
          ) : (
            <span className="initials" aria-hidden="true">
              {who[0]}
            </span>
          )}
          <div className="tight">
            <strong>{who}</strong>
            <p>{text}</p>
            {i === 1 && (sentry || (!linear && !datadog && !github)) && (
              <small>Sentry · Example issue</small>
            )}
          </div>
        </div>
      ))}
      <div className="divider">
        <small>
          Mention @Hoot for a direct reply. In Smart mode, Hoot can also help without a mention.
        </small>
      </div>
    </aside>
  );
}
