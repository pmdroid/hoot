import {
  Activity,
  Bell,
  Brain,
  ChartNoAxesCombined,
  ChevronRight,
  ChevronsUpDown,
  CircleHelp,
  Clock,
  Hash,
  LayoutDashboard,
  List,
  LogOut,
  Menu,
  PanelLeft,
  Pin,
  Plug,
  Plus,
  Search,
  Settings2,
  X,
} from "lucide-react";
import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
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

const icons = {
  home: LayoutDashboard,
  hash: Hash,
  plug: Plug,
  memory: Brain,
  activity: Activity,
  costs: ChartNoAxesCombined,
  settings: Settings2,
  list: List,
  clock: Clock,
  menu: Menu,
  panel: PanelLeft,
  close: X,
  pin: Pin,
  search: Search,
};

export function ShellIcon({ name }: { name: keyof typeof icons }) {
  const Icon = icons[name];
  return <Icon aria-hidden="true" size={17} strokeWidth={1.8} />;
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

const PinContext = createContext<{
  pins: ShellChannel[];
  togglePin: (channel: ShellChannel) => void;
} | null>(null);

export function ChannelPin({ channel }: { channel: ShellChannel }) {
  const state = useContext(PinContext);
  if (!state) return null;
  const pinned = state.pins.some((item) => item.id === channel.id);
  return (
    <button
      type="button"
      className="button"
      aria-label={pinned ? "Unpin channel" : "Pin channel"}
      aria-pressed={pinned}
      onClick={() => state.togglePin(channel)}
    >
      <Pin size={15} fill={pinned ? "currentColor" : "none"} />
      {pinned ? "Pinned" : "Pin"}
    </button>
  );
}

type Props = {
  session: Session;
  channels: ShellChannel[];
  /** Stable id of the current destination, for example "channel:C123". */
  current?: string;
  section?: string;
  /** Connections and Settings are workspace destinations for admins. */
  workspace?: boolean;
  actions?: ReactNode;
  notifications?: string[];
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
  section,
  workspace = false,
  actions,
  notifications,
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
  const [account, setAccount] = useState(false);
  const [alerts, setAlerts] = useState(false);
  const [help, setHelp] = useState(false);
  const role = "Workspace " + session.role;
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

  const register = useCallback((id: string, value: boolean) => {
    setDirty((rows) => {
      if (!!rows[id] === value) return rows;
      if (value) return { ...rows, [id]: true };
      const next = { ...rows };
      delete next[id];
      return next;
    });
  }, []);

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
    const desktop = matchMedia("(min-width:961px)");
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
    icon: keyof typeof icons;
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
        id: "usage",
        label: "Usage & costs",
        href: "/?usage",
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
  function displayLabel(id: string, label: string) {
    return id === "channels" ? "Channels" : label;
  }
  function link({ id, label, href, icon }: Destination) {
    const channel = id.startsWith("channel:");
    return (
      <a
        key={id}
        href={href}
        title={displayLabel(id, label)}
        aria-label={label}
        aria-current={current === id ? "page" : undefined}
        onClick={(event) => go(href, event)}
      >
        <ShellIcon name={icon} />
        <span>{channel ? label.slice(1) : displayLabel(id, label)}</span>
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
            <a href={home} onClick={(event) => go(home, event)}>
              <Mark name="slack" size={18} />
              <span>{session.team}</span>
            </a>
            <ChevronRight size={14} aria-hidden="true" />
            {active?.id.startsWith("channel:") && (
              <>
                <a href="/?channels" onClick={(event) => go("/?channels", event)}>
                  Channels
                </a>
                <ChevronRight size={14} aria-hidden="true" />
              </>
            )}
            {section && (
              <>
                <a
                  href="/?settings=general"
                  aria-label="Workspace preferences"
                  onClick={(event) => go("/?settings=general", event)}
                >
                  Settings
                </a>
                <ChevronRight size={14} aria-hidden="true" />
              </>
            )}
            <strong>
              {section ?? (active ? displayLabel(active.id, active.label) : "Channels")}
            </strong>
          </nav>
          {notifications && (
            <div className="shell-tools row">
              {actions}
              <button
                type="button"
                className="shell-bell"
                aria-label="Notifications"
                onClick={() => setAlerts(true)}
              >
                <Bell size={19} />
                {notifications.length > 0 && <i />}
              </button>
            </div>
          )}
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
                      <Plus size={17} aria-hidden="true" />
                    </button>
                  </div>
                  {pinned.map((c) => link(channelLink(c)))}
                  {recent
                    .filter((c, i) => (!pinned.length && i < 4) || "channel:" + c.id === current)
                    .map((c) => link(channelLink(c)))}
                </>
              )}
            </nav>
            <div className="sidebar-account">
              <button
                type="button"
                className="shell-help"
                title="Help & resources"
                aria-label="Help & resources"
                onClick={() => {
                  setOpen(false);
                  setHelp(true);
                }}
              >
                <CircleHelp size={19} />
                <span>Help & resources</span>
              </button>
              <button
                type="button"
                className="shell-profile"
                title={session.name}
                aria-label={session.name + ", " + role}
                onClick={() => {
                  setOpen(false);
                  setAccount(true);
                }}
              >
                <Person user={session} caption={role} />
                <ChevronsUpDown size={16} />
              </button>
            </div>
          </aside>
          <div className="shell-main" inert={open}>
            <PinContext.Provider value={{ pins, togglePin }}>{children}</PinContext.Provider>
          </div>
        </div>
      </div>
      {alerts && notifications && (
        <Dialog title="Notifications" onClose={() => setAlerts(false)}>
          {notifications.length ? (
            notifications.map((note) => <p key={note}>{note}</p>)
          ) : (
            <p>All caught up.</p>
          )}
          <div className="actions">
            <button
              className="button"
              onClick={() => {
                setAlerts(false);
                go("/?activation");
              }}
            >
              Manage team replies
            </button>
            <button
              className="button"
              onClick={() => {
                setAlerts(false);
                go("/?connections");
              }}
            >
              Connections
            </button>
          </div>
        </Dialog>
      )}
      {account && (
        <Dialog title={session.name || session.actor} onClose={() => setAccount(false)}>
          <p>
            {session.team} · {role}
          </p>
          <div className="actions">
            {workspace && (
              <button
                className="button"
                onClick={() => {
                  setAccount(false);
                  go("/?settings=general");
                }}
              >
                Workspace settings
              </button>
            )}
            {onSignOut && (
              <button
                type="button"
                className="button"
                onClick={() => {
                  setAccount(false);
                  onSignOut();
                }}
              >
                <LogOut size={16} /> Sign out
              </button>
            )}
          </div>
        </Dialog>
      )}
      {help && (
        <Dialog title="Help & resources" onClose={() => setHelp(false)}>
          <p>
            Use Ctrl+K or ⌘K to find channels and pages. Use the plus button in the sidebar to pin
            your most visited channels.
          </p>
          <div className="actions">
            <button
              className="button"
              onClick={() => {
                setHelp(false);
                setSearch("");
              }}
            >
              Search
            </button>
            {workspace && (
              <a
                className="button"
                href="/docs/installation"
                target="_blank"
                rel="noopener noreferrer"
              >
                Setup guides ↗
              </a>
            )}
          </div>
        </Dialog>
      )}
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
