import { createContext, useContext, useEffect, useId, useRef, useState } from "react";
import type { ReactNode } from "react";
import { Mark, Person } from "./shared";
import type { Session } from "./types";

/**
 * A channel the signed-in actor has visited. The sidebar only links to channels
 * the actor could open before: remembered per team and actor, never shared.
 */
export type ShellChannel = { id: string; name: string };

const CHANNEL_KEY = "hoot-shell-channels";

function channelStoreKey(session: Session) {
  return CHANNEL_KEY + ":" + session.team_id + ":" + session.actor;
}

export function rememberedChannels(session: Session): ShellChannel[] {
  try {
    const raw = localStorage.getItem(channelStoreKey(session));
    if (!raw) return [];
    const value = JSON.parse(raw) as ShellChannel[];
    if (!Array.isArray(value)) return [];
    return value.filter(
      (item) =>
        typeof item?.id === "string" &&
        /^C[A-Z0-9]{1,63}$/.test(item.id) &&
        typeof item?.name === "string",
    );
  } catch {
    return [];
  }
}

export function rememberChannel(session: Session, channel: ShellChannel) {
  if (!/^C[A-Z0-9]{1,63}$/.test(channel.id) || !channel.name) return;
  try {
    const rows = rememberedChannels(session).filter((item) => item.id !== channel.id);
    localStorage.setItem(channelStoreKey(session), JSON.stringify([channel, ...rows].slice(0, 12)));
  } catch {
    /* storage may be blocked */
  }
}

export function forgetChannels(session: Session) {
  try {
    localStorage.removeItem(channelStoreKey(session));
  } catch {
    /* ignore */
  }
}

type Guard = { dirty: boolean; register: (id: string, dirty: boolean) => void };
const GuardContext = createContext<Guard | null>(null);

/**
 * Tell the shell that a form currently has unsaved edits. The id is stable for
 * the lifetime of the form so several forms can report independently.
 */
export function useUnsavedChanges(dirty: boolean) {
  const guard = useContext(GuardContext);
  const id = useId();
  useEffect(() => {
    guard?.register(id, dirty);
    return () => guard?.register(id, false);
  }, [guard, id, dirty]);
}

type Props = {
  session: Session;
  channels: ShellChannel[];
  /** Stable id of the current destination, for example "channel:C123". */
  current?: string;
  /** Connections and Settings are workspace destinations for admins. */
  workspace?: boolean;
  /** Remaining legacy destinations, kept reachable until their replacement. */
  more?: { id: string; label: string; href: string }[];
  children: ReactNode;
  onNavigate: (href: string) => void;
  onSignOut?: () => void;
};

/**
 * The single dashboard shell: one midnight sidebar for channel and workspace
 * views, addressable links, a mobile drawer and one unsaved-changes guard.
 */
export function Shell({
  session,
  channels,
  current,
  workspace = false,
  more = [],
  children,
  onNavigate,
  onSignOut,
}: Props) {
  const [open, setOpen] = useState(false);
  const [dirty, setDirty] = useState<Record<string, boolean>>({});
  const [pending, setPending] = useState<string>();
  const menu = useRef<HTMLButtonElement>(null);
  const trigger = useRef<HTMLElement | null>(null);
  const isDirty = Object.values(dirty).some(Boolean);

  function register(id: string, value: boolean) {
    setDirty((rows) => (!!rows[id] === value ? rows : { ...rows, [id]: value }));
  }

  function go(href: string, event?: { preventDefault: () => void; currentTarget: HTMLElement }) {
    event?.preventDefault();
    if (href === location.pathname + location.search) {
      setOpen(false);
      return;
    }
    if (isDirty) {
      trigger.current = event?.currentTarget ?? null;
      setPending(href);
      return;
    }
    setOpen(false);
    onNavigate(href);
  }

  function discard() {
    if (!pending) return;
    const href = pending;
    setPending(undefined);
    setDirty({});
    setOpen(false);
    onNavigate(href);
  }

  function keepEditing() {
    setPending(undefined);
    trigger.current?.focus();
  }

  useEffect(() => {
    if (!open) return;
    function escape(event: KeyboardEvent) {
      if (event.key === "Escape") {
        setOpen(false);
        menu.current?.focus();
      }
    }
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [open]);

  const link = (href: string, label: string, id: string, extra?: string) => (
    <a
      key={id}
      href={href}
      className={extra}
      aria-current={current === id ? "page" : undefined}
      onClick={(event) => go(href, event)}
    >
      {label}
    </a>
  );

  return (
    <GuardContext.Provider value={{ dirty: isDirty, register }}>
      <div className="app-shell">
        <header className="app-header">
          <button
            ref={menu}
            type="button"
            className="menu-toggle"
            aria-expanded={open}
            aria-controls="app-sidebar"
            onClick={() => setOpen((value) => !value)}
          >
            <span aria-hidden="true">☰</span> Menu
          </button>
          <a className="brand app-brand" href="/" onClick={(event) => go("/", event)}>
            <Mark name="owl" size={33} />
            Hoot
          </a>
          <div className="app-header-account">
            <Person user={session} caption={session.team} />
          </div>
        </header>
        <div className="app-body">
          <aside id="app-sidebar" className={open ? "sidebar open" : "sidebar"}>
            <a className="brand app-brand" href="/" onClick={(event) => go("/", event)}>
              <Mark name="owl" size={33} />
              Hoot
            </a>
            <nav aria-label="Primary">
              <p className="sidebar-label">Slack channels</p>
              {channels.map((channel) =>
                link(
                  "/?" + new URLSearchParams({ channel: channel.id, tab: "general" }),
                  "#" + channel.name,
                  "channel:" + channel.id,
                  "sidebar-channel",
                ),
              )}
              {link("/?channels", "Browse channels", "channels")}
              {workspace && (
                <>
                  <p className="sidebar-label">Workspace</p>
                  {link("/?connections", "Connections", "connections")}
                  {link("/?settings=general", "Settings", "settings")}
                  {more.map((item) => link(item.href, item.label, item.id))}
                </>
              )}
            </nav>
            <div className="sidebar-account">
              <Person user={session} caption={session.team + " · " + session.role} />
              {onSignOut && (
                <button type="button" className="link" onClick={onSignOut}>
                  Sign out
                </button>
              )}
            </div>
          </aside>
          <div className="shell-main">{children}</div>
        </div>
      </div>
      {pending && (
        <div className="dialog-backdrop">
          <div
            className="panel pad stack dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby="unsaved-title"
          >
            <h2 id="unsaved-title">Discard unsaved changes?</h2>
            <p>This page has edits that have not been saved. Leaving now loses them.</p>
            <div className="actions">
              <button type="button" className="button" autoFocus onClick={keepEditing}>
                Keep editing
              </button>
              <button type="button" className="button danger" onClick={discard}>
                Discard and leave
              </button>
            </div>
          </div>
        </div>
      )}
    </GuardContext.Provider>
  );
}
