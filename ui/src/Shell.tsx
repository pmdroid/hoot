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
  questions: "M4 4h16v12H9l-5 4zM8 8h8m-8 4h5",
  clock: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0M12 7v5l3 2",
  home: "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
  costs: "M4 20V13M10 20V9M16 20V12M4 9l6-5 6 3 5-5",
  memory: "M12 6c-3-3-6-3-10-2v14c4-1 7-1 10 2 3-3 6-3 10-2V4c-4-1-7-1-10 2v14",
  activity: "M2 12h5l3-9 4 18 3-9h5",
  pin: "M15 3l6 6-4 1-5 5-1 5-7-7 5-1 5-5zM8 16l-5 5",
  close: "M5 5l14 14M19 5 5 19",
  logout: "M10 4H4v16h6m-1-8h12m-5-5 5 5-5 5",
  help: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0M9 9a3 3 0 1 1 4 3c-1 .5-1 1-1 2m0 3v.01",
  search: "M20 20l-4.3-4.3M17 10.5a6.5 6.5 0 1 1-13 0 6.5 6.5 0 0 1 13 0",
  hash: "M5 9h14M4 15h14M11 4 7 20M17 4l-4 16",
  list: "M8 6h12M8 12h12M8 18h12M4 6h.01M4 12h.01M4 18h.01",
  plug: "M9 3v5m6-5v5m-8 0h10v4a5 5 0 0 1-10 0V8m5 9v4",
  settings: "M4 7h16M4 17h16M8 4v6m8 4v6",
  panel: "M4 5h16v14H4zM9 5v14",
  menu: "M4 6h16M4 12h16M4 18h16",
} as const;

export function ShellIcon({ name }: { name: keyof typeof iconPaths }) {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 24 24"
      width="17"
      height="17"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d={iconPaths[name]} />
    </svg>
  );
}

const CHANNEL_KEY = "hoot-shell-channels";

function channelStoreKey(session: Session) {
  return CHANNEL_KEY + ":" + session.team_id + ":" + session.actor;
}

function loadChannels(session: Session, suffix = ""): ShellChannel[] {
  try {
    const raw = localStorage.getItem(channelStoreKey(session) + suffix);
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

export function rememberedChannels(session: Session) {
  return loadChannels(session);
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
    localStorage.removeItem(channelStoreKey(session) + ":pins");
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
  actions?: ReactNode;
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
  actions,
  children,
  onNavigate,
  onSignOut,
}: Props) {
  const [open, setOpen] = useState(false);
  const [compact, setCompact] = useState(() => {
    try {
      return sessionStorage.getItem("hoot-compact") === "1";
    } catch {
      return false;
    }
  });
  const [pins, setPins] = useState(() => loadChannels(session, ":pins"));
  const [manage, setManage] = useState(false);
  const closeMenu = useRef<HTMLButtonElement>(null);
  function togglePin(row: ShellChannel) {
    const next = pins.some((c) => c.id === row.id)
      ? pins.filter((c) => c.id !== row.id)
      : [...pins, row];
    setPins(next);
    try {
      localStorage.setItem(channelStoreKey(session) + ":pins", JSON.stringify(next));
    } catch {
      /* Browser storage may be disabled. */
    }
  }
  function toggleSidebar() {
    setCompact(!compact);
    try {
      sessionStorage.setItem("hoot-compact", compact ? "0" : "1");
    } catch {
      /* Keep the in-memory preference. */
    }
  }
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
    const desktop = matchMedia("(min-width:801px)");
    function reset() {
      setOpen(false);
    }
    desktop.addEventListener("change", reset);
    closeMenu.current?.focus();
    function escape(event: KeyboardEvent) {
      if (event.key === "Escape" && !event.defaultPrevented) {
        setOpen(false);
        requestAnimationFrame(() => menu.current?.focus());
      }
    }
    window.addEventListener("keydown", escape);
    return () => {
      desktop.removeEventListener("change", reset);
      window.removeEventListener("keydown", escape);
    };
  }, [open]);

  useEffect(() => {
    function shortcut(event: KeyboardEvent) {
      if (
        !document.querySelector('[role="dialog"]') &&
        (event.metaKey || event.ctrlKey) &&
        event.key.toLowerCase() === "k"
      ) {
        event.preventDefault();
        setOpen(false);
        setSearch("");
      }
    }
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, []);

  const channelHref = (id: string, tab = "general") =>
    "/?" + new URLSearchParams({ channel: id, tab });
  const unique = new Map([...pins, ...channels].map((c) => [c.id, c]));
  const pinned = pins.map((c) => unique.get(c.id)!);
  const recent = [...unique.values()].filter((c) => !pins.some((pin) => pin.id === c.id));
  type Destination = {
    id: string;
    label: string;
    href: string;
    icon: keyof typeof iconPaths;
    keywords?: string;
  };
  const primary: Destination[] = [
    { id: "channels", label: "Browse channels", href: "/?channels", icon: "hash" },
  ];
  const extras: Destination[] = [];
  if (workspace) {
    primary.unshift({ id: "home", label: "Overview", href: "/", icon: "home" });
    primary.push(
      {
        id: "connections",
        label: "Connections",
        href: "/?connections",
        icon: "plug",
        keywords: "apps",
      },
      { id: "memory", label: "Memory", href: "/?memory", icon: "memory" },
      { id: "activity", label: "Recent activity", href: "/?activity", icon: "activity" },
      {
        id: "costs",
        label: "Usage & costs",
        href: "/?settings=costs",
        icon: "costs",
        keywords: "budget spend",
      },
      {
        id: "settings",
        label: "Settings",
        href: "/?settings=general",
        icon: "settings",
        keywords: "general channel defaults guidance",
      },
    );
    extras.push({
      id: "activation",
      label: "Team replies",
      href: "/?activation",
      icon: "list",
      keywords: "activate pause",
    });
    for (const [name, keywords] of [
      ["Intelligence", "model OpenRouter"],
      ["Security", "network restrictions"],
      ["Administrators", "roles"],
      ["Sandboxes", "virtual machines"],
      ["Advanced", "queue diagnostics"],
    ]) {
      extras.push({
        id: name,
        label: "Settings / " + name,
        href: "/?settings=" + name.toLowerCase(),
        icon: "settings",
        keywords,
      });
    }
  }
  const channelLink = (c: ShellChannel): Destination => ({
    id: "channel:" + c.id,
    label: "#" + c.name,
    href: channelHref(c.id),
    icon: "hash",
  });
  const destinations = [...primary, ...extras, ...[...unique.values()].map(channelLink)];
  const active = destinations.find((d) => d.id === current);
  const matches =
    search === undefined
      ? []
      : [
          ...destinations,
          ...[...unique.values()].flatMap((c) =>
            ["access", "automations", "memory", "activity"].map((tab) => ({
              id: c.id + ":" + tab,
              label:
                "#" +
                c.name +
                " / " +
                (tab === "access" ? "Tools & access" : tab[0].toUpperCase() + tab.slice(1)),
              href: channelHref(c.id, tab),
              keywords: tab === "automations" ? "schedules watches" : "",
            })),
          ),
        ].filter((d) =>
          search
            .trim()
            .toLowerCase()
            .split(/\s+/)
            .every((word) => (d.label + " " + (d.keywords ?? "")).toLowerCase().includes(word)),
        );
  function link({ id, label, href, icon }: Destination) {
    const channel = id.startsWith("channel:");
    return (
      <a
        key={id}
        href={href}
        title={label}
        aria-label={label}
        aria-current={current === id ? "page" : undefined}
        onClick={(event) => go(href, event)}
      >
        <ShellIcon name={icon} />
        <span>{channel ? label.slice(1) : label}</span>
        {channel && <b aria-hidden="true">{label.slice(1, 4)}</b>}
      </a>
    );
  }
  function dismissMenu() {
    setOpen(false);
    requestAnimationFrame(() => menu.current?.focus());
  }
  const home = workspace ? "/" : "/?channels";
  return (
    <GuardContext.Provider value={{ dirty: isDirty, register }}>
      <div className={"app-shell" + (compact ? " compact" : "")}>
        <header className="app-header">
          <button
            ref={menu}
            type="button"
            className="menu-toggle"
            aria-label="Menu"
            aria-expanded={open}
            aria-controls="app-sidebar"
            onClick={() => setOpen(!open)}
          >
            <ShellIcon name="menu" />
          </button>
          <button
            type="button"
            className="desktop-toggle"
            aria-label="Toggle sidebar"
            title={compact ? "Expand sidebar" : "Collapse sidebar"}
            aria-expanded={!compact}
            aria-controls="app-sidebar"
            onClick={toggleSidebar}
          >
            <ShellIcon name="panel" />
          </button>
          <nav className="shell-crumbs" aria-label="Breadcrumb">
            <Mark name="slack" size={18} />
            <span>{session.team}</span>
            <span aria-hidden="true">›</span>
            <strong>{active?.label ?? "Channels"}</strong>
          </nav>
          {actions}
        </header>
        <div className="app-body">
          {open && (
            <button
              type="button"
              tabIndex={-1}
              className="sidebar-scrim"
              aria-label="Dismiss navigation"
              onClick={dismissMenu}
            />
          )}
          <aside id="app-sidebar" className={open ? "sidebar open" : "sidebar"}>
            <div className="between">
              <a
                className="brand app-brand"
                href={home}
                aria-label="Hoot"
                onClick={(event) => go(home, event)}
              >
                <Mark name="owl" size={35} />
                <span>Hoot</span>
              </a>
              <button
                ref={closeMenu}
                type="button"
                aria-label="Close navigation"
                className="drawer-close"
                onClick={dismissMenu}
              >
                <ShellIcon name="close" />
              </button>
            </div>
            <button
              className="shell-search"
              type="button"
              title="Search"
              aria-label="Search"
              onClick={() => {
                setOpen(false);
                setSearch("");
              }}
            >
              <ShellIcon name="search" />
              <span>Search</span>
              <kbd aria-hidden="true">
                {/Mac|iPhone|iPad/.test(navigator.platform) ? "⌘ K" : "Ctrl K"}
              </kbd>
            </button>
            <nav aria-label="Primary">
              {workspace && <p className="sidebar-label">Workspace</p>}
              {primary.map(link)}
              {unique.size > 0 && (
                <>
                  <div className="sidebar-label between">
                    {pinned.length ? "Pinned channels" : "Channels"}
                    <button
                      type="button"
                      aria-label="Manage pinned channels"
                      title="Manage pinned channels"
                      onClick={() => {
                        setOpen(false);
                        setManage(true);
                      }}
                    >
                      <ShellIcon name="pin" />
                    </button>
                  </div>
                  {pinned.map((c) => link(channelLink(c)))}
                  {pinned.length > 0 && recent.length > 0 && (
                    <p className="sidebar-label">Channels</p>
                  )}
                  {recent
                    .filter((c, i) => i < 5 || "channel:" + c.id === current)
                    .map((c) => link(channelLink(c)))}
                </>
              )}
            </nav>
            <div className="sidebar-account">
              {workspace && (
                <a
                  href="/docs/installation"
                  title="Setup guides"
                  aria-label="Setup guides"
                  target="_blank"
                  rel="noopener noreferrer"
                >
                  <ShellIcon name="help" />
                  <span>Setup guides</span>
                </a>
              )}
              <Person user={session} caption={session.team + " · " + session.role} />
              {onSignOut && (
                <button
                  type="button"
                  className="link"
                  aria-label="Sign out"
                  title="Sign out"
                  onClick={onSignOut}
                >
                  <ShellIcon name="logout" />
                  <span>Sign out</span>
                </button>
              )}
            </div>
          </aside>
          <div className="shell-main" inert={open}>
            {children}
          </div>
        </div>
      </div>
      {manage && (
        <Dialog title="Pinned channels" onClose={() => setManage(false)}>
          <p>Pin a channel to keep it in your sidebar on this device.</p>
          <div className="shell-search-results">
            {[...unique.values()].map((c) => (
              <button
                key={c.id}
                className="between"
                type="button"
                aria-pressed={pins.some((pin) => pin.id === c.id)}
                onClick={() => togglePin(c)}
              >
                #{c.name}
                <ShellIcon name="pin" />
              </button>
            ))}
          </div>
          <button type="button" className="button primary" onClick={() => setManage(false)}>
            Done
          </button>
        </Dialog>
      )}
      {search !== undefined && (
        <Dialog title="Search" onClose={() => setSearch(undefined)}>
          <label htmlFor="shell-destination-search">Channels and workspace</label>
          <input
            id="shell-destination-search"
            type="search"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && matches.length && !event.nativeEvent.isComposing) {
                setSearch(undefined);
                go(matches[0].href, event);
              }
            }}
          />
          <div className="shell-search-results" key={search}>
            {matches.map(({ id, label, href }) => (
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
            {!matches.length && <p>No matching destinations.</p>}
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
