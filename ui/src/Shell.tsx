import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { Dialog } from "./controls";
import { GuardContext } from "./guard";
import { Mark, Person } from "./shared";
import type { Session } from "./types";

/**
 * A channel the signed-in actor has visited. The sidebar only links to channels
 * the actor could open before: remembered per team and actor, never shared.
 */
export type ShellChannel = { id: string; name: string };

const iconPaths = {
  search: "M20 20l-4.3-4.3M17 10.5a6.5 6.5 0 1 1-13 0 6.5 6.5 0 0 1 13 0",
  hash: "M5 9h14M4 15h14M11 4 7 20M17 4l-4 16",
  list: "M8 6h12M8 12h12M8 18h12M4 6h.01M4 12h.01M4 18h.01",
  plug: "M9 3v5m6-5v5m-8 0h10v4a5 5 0 0 1-10 0V8m5 9v4",
  settings: "M4 7h16M4 17h16M8 4v6m8 4v6",
  panel: "M4 5h16v14H4zM9 5v14",
  menu: "M4 6h16M4 12h16M4 18h16",
} as const;

function ShellIcon({ name }: { name: keyof typeof iconPaths }) {
  return (
    <svg aria-hidden="true" viewBox="0 0 24 24" width="17" height="17" fill="none"
      stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d={iconPaths[name]} />
    </svg>
  );
}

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
  const [search, setSearch] = useState<string>();
  const menu = useRef<HTMLButtonElement>(null);
  const isDirty = Object.values(dirty).some(Boolean);

  function register(id: string, value: boolean) {
    setDirty((rows) => (!!rows[id] === value ? rows : { ...rows, [id]: value }));
  }

  function go(href: string, event?: { preventDefault: () => void }) {
    event?.preventDefault();
    if (href === location.pathname + location.search) {
      setOpen(false);
      return;
    }
    if (isDirty) {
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

  useEffect(() => {
    function shortcut(event: KeyboardEvent) {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setSearch("");
      }
    }
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, []);

  const channelHref = (id: string) =>
    "/?" + new URLSearchParams({ channel: id, tab: "general" });
  const destinations = [
    ...channels.map((channel) => ({
      id: "channel:" + channel.id,
      label: "#" + channel.name,
      href: channelHref(channel.id),
    })),
    { id: "channels", label: "Browse channels", href: "/?channels" },
    ...(workspace
      ? [
          { id: "connections", label: "Connections", href: "/?connections" },
          { id: "settings", label: "Settings", href: "/?settings=general" },
          ...more,
        ]
      : []),
  ];
  const active = destinations.find((destination) => destination.id === current);
  const channelSection = !current || current === "channels" || current.startsWith("channel:");

  const link = (href: string, label: string, id: string, icon?: keyof typeof iconPaths) => (
    <a
      key={id}
      href={href}
      aria-label={icon === "hash" ? "#" + label : undefined}
      aria-current={current === id ? "page" : undefined}
      onClick={(event) => go(href, event)}
    >
      {icon && <ShellIcon name={icon} />}
      <span>{label}</span>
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
            aria-label="Menu"
            aria-expanded={open}
            aria-controls="app-sidebar"
            onClick={() => setOpen((value) => !value)}
          >
            <ShellIcon name="menu" />
          </button>
          <nav className="shell-crumbs" aria-label="Breadcrumb">
            <ShellIcon name="panel" />
            <span>{session.team}</span>
            <span aria-hidden="true">›</span>
            <span>{channelSection ? "Channels" : "Workspace"}</span>
            {active && (
              <>
                <span aria-hidden="true">›</span>
                <strong>{active.label}</strong>
              </>
            )}
          </nav>
        </header>
        <div className="app-body">
          <aside id="app-sidebar" className={open ? "sidebar open" : "sidebar"}>
            <a className="brand app-brand" href="/" onClick={(event) => go("/", event)}>
              <Mark name="owl" size={33} />
              Hoot
            </a>
            <button className="shell-search" type="button" onClick={() => setSearch("")}>
              <ShellIcon name="search" />
              Search
              <kbd aria-hidden="true">⌘ K</kbd>
            </button>
            <nav aria-label="Primary">
              <p className="sidebar-label">Channels</p>
              {channels.map((channel) =>
                link(
                  channelHref(channel.id),
                  channel.name,
                  "channel:" + channel.id,
                  "hash",
                ),
              )}
              {link("/?channels", "Browse channels", "channels", "list")}
              {workspace && (
                <>
                  <p className="sidebar-label">Workspace</p>
                  {link("/?connections", "Connections", "connections", "plug")}
                  {link("/?settings=general", "Settings", "settings", "settings")}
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
      {search !== undefined && (
        <Dialog title="Search" onClose={() => setSearch(undefined)}>
          <label htmlFor="shell-destination-search">Channels and workspace</label>
          <input
            id="shell-destination-search"
            type="search"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
          <div className="shell-search-results">
            {destinations
              .filter(({ label }) => label.toLowerCase().includes(search.trim().toLowerCase()))
              .map(({ id, label, href }) => (
                <a
                  key={id}
                  href={href}
                  onClick={(event) => {
                    setSearch(undefined);
                    go(href, event);
                  }}
                >
                  {label}
                </a>
              ))}
          </div>
        </Dialog>
      )}
      {pending && (
        <Dialog title="Discard unsaved changes?" onClose={keepEditing}>
          <p>This page has edits that have not been saved. Leaving now loses them.</p>
          <div className="actions">
            <button type="button" className="button" onClick={keepEditing}>
              Keep editing
            </button>
            <button type="button" className="button danger" onClick={discard}>
              Discard and leave
            </button>
          </div>
        </Dialog>
      )}
    </GuardContext.Provider>
  );
}
