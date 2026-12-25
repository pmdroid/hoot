import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { ApiError } from "./api";
import { McpChannels } from "./McpChannels";
import { McpTools } from "./McpTools";
import { SearchField, StatusPill } from "./controls";
import { type McpStarter, validateMcpDirectory } from "./mcp-directory";
import { McpOAuthApps, httpsOAuthUrl, nativeId, type useNativeMcpOAuth } from "./McpOAuthApps";
import { Mark, PluginMark, useDashboard } from "./shared";

const api = "apps/mcp-connections";
const headerName = /^[A-Za-z][A-Za-z0-9-]{0,63}$/;
const maxHeaders = 4;
const pageSize = 12;
const blockedHeaders = new Set([
  "connection",
  "content-length",
  "content-type",
  "cookie",
  "host",
  "origin",
  "referer",
  "transfer-encoding",
  "upgrade",
  "proxy-authorization",
  "accept",
]);

function mcpEndpoint(input: string) {
  const raw = input.trim();
  if (!raw.startsWith("https://") || raw.length > 2048 || /[?#\s\\]/.test(raw)) return undefined;
  try {
    const url = new URL(raw);
    if (!url.hostname || url.username || url.password || url.port) return undefined;
    return raw;
  } catch {
    return undefined;
  }
}

type Saved = {
  id: string;
  revision: number;
  display_name: string;
  endpoint: string;
  status: "saved" | "needs_authorization" | "authorized" | "verified";
  discovery?: "tools" | "empty" | "failed";
  icon?: McpStarter["icon"];
  auth: string;
  /** Only a sign-in that is not one person's can be shared with channels. */
  shareable: boolean;
};

export function mcpConnectionHealth(row: Saved) {
  if (row.status === "needs_authorization")
    return { label: "Needs authorization", tone: "warn" } as const;
  if (row.discovery === "tools") return { label: "Tools discovered", tone: "good" } as const;
  if (row.discovery === "empty") return { label: "No tools found", tone: "neutral" } as const;
  if (row.discovery === "failed") return { label: "Discovery failed", tone: "warn" } as const;
  return { label: row.status === "authorized" ? "Authorized" : "Saved", tone: "neutral" } as const;
}

function trustedIcon(icon: McpStarter["icon"]): McpStarter["icon"] {
  if (
    !icon ||
    typeof icon.path !== "string" ||
    icon.path.length > 4096 ||
    !/^[Mm][0-9MmLlHhVvCcSsQqTtAaZz., +-]+$/.test(icon.path) ||
    typeof icon.color !== "string" ||
    !/^#[0-9a-f]{6}$/i.test(icon.color)
  )
    return undefined;
  return icon;
}

function savedConnection(value: unknown): Saved {
  if (!value || typeof value !== "object") throw new Error("Invalid connection");
  const row = value as Partial<Saved>;
  if (
    typeof row.id !== "string" ||
    !nativeId.test(row.id) ||
    typeof row.revision !== "number" ||
    !Number.isSafeInteger(row.revision) ||
    row.revision < 0 ||
    typeof row.display_name !== "string" ||
    !row.display_name.trim() ||
    row.display_name.length > 100 ||
    typeof row.endpoint !== "string" ||
    !mcpEndpoint(row.endpoint) ||
    (row.status !== "saved" &&
      row.status !== "needs_authorization" &&
      row.status !== "authorized" &&
      row.status !== "verified")
  )
    throw new Error("Invalid connection");
  return {
    id: row.id,
    revision: row.revision,
    display_name: row.display_name,
    endpoint: row.endpoint,
    status: row.status,
    discovery:
      row.discovery === "tools" || row.discovery === "empty" || row.discovery === "failed"
        ? row.discovery
        : undefined,
    icon: trustedIcon(row.icon),
    auth: (value as { auth?: { kind?: string } }).auth?.kind ?? "",
    shareable: ["headers", "none"].includes(
      (value as { auth?: { kind?: string } }).auth?.kind ?? "",
    ),
  };
}

type Options = {
  state: "hidden" | "loading" | "ready" | "unavailable" | "error";
  connections: Saved[];
};

export function useMcpConnections(enabled: boolean) {
  const { request } = useDashboard();
  const [options, setOptions] = useState<Options>({ state: "loading", connections: [] });
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    const abort = new AbortController();
    request<{ connections: unknown[] }>(api, undefined, abort.signal)
      .then((data) => {
        if (!abort.signal.aborted)
          setOptions({ state: "ready", connections: data.connections.map(savedConnection) });
      })
      .catch((error) => {
        if (!abort.signal.aborted)
          setOptions({
            state: error instanceof ApiError && error.status === 404 ? "unavailable" : "error",
            connections: [],
          });
      });
    return () => abort.abort();
  }, [enabled, request, retry]);
  useEffect(() => {
    if (!enabled) return;
    const recheck = (event: PageTransitionEvent) => {
      if (event.persisted) setRetry((n) => n + 1);
    };
    window.addEventListener("pageshow", recheck);
    return () => window.removeEventListener("pageshow", recheck);
  }, [enabled]);
  const refresh = useCallback(() => {
    setOptions((current) =>
      current.state === "ready" ? current : { state: "loading", connections: [] },
    );
    setRetry((n) => n + 1);
  }, []);
  return {
    ...((enabled ? options : { state: "hidden", connections: [] }) as Options),
    refresh,
    observe: useCallback((id: string, revision: number, discovery: "tools" | "empty") => {
      setOptions((current) => ({
        ...current,
        connections: current.connections.map((row) =>
          row.id === id && row.revision === revision && row.status !== "needs_authorization"
            ? { ...row, discovery }
            : row,
        ),
      }));
    }, []),
    add: (next: Saved) =>
      setOptions(({ connections }) => ({ state: "ready", connections: [...connections, next] })),
    remove: (id: string) =>
      setOptions(({ connections }) => ({
        state: "ready",
        connections: connections.filter((row) => row.id !== id),
      })),
  };
}

type ToolPreview = { name: string; description: string; input_schema: string };
type Discovery = {
  actor: string;
  revision: number;
  tools: ToolPreview[];
};

function parsePreview(input: unknown): ToolPreview[] {
  if (!Array.isArray(input) || input.length > 512) throw new Error("Invalid MCP preview");
  return input.map((tool: unknown) => {
    if (!tool || typeof tool !== "object") throw new Error("Invalid MCP tool");
    const { name, description, input_schema } = tool as Partial<{
      name: string;
      description: string;
      input_schema: object;
    }>;
    if (
      typeof name !== "string" ||
      !name.length ||
      name.length > 128 ||
      typeof description !== "string" ||
      !input_schema ||
      typeof input_schema !== "object" ||
      Array.isArray(input_schema)
    )
      throw new Error("Invalid MCP tool metadata");
    return {
      name,
      description: description.slice(0, 700),
      input_schema: JSON.stringify(input_schema, null, 2).slice(0, 16_384),
    };
  });
}

function ToolPreviewResults({ tools }: { tools: ToolPreview[] }) {
  const [choice, setChoice] = useState(0);
  const tool = tools[choice];
  return (
    <section className="stack panel pad mcp-preview" aria-label="Discovered tool preview">
      <div className="between">
        <strong>
          {tools.length === 1 ? "1 tool discovered" : tools.length + " tools discovered"}
        </strong>
      </div>
      {tool && (
        <>
          <label>
            Tool metadata
            <select value={choice} onChange={(e) => setChoice(Number(e.target.value))}>
              {tools.map(({ name }, index) => (
                <option value={index} key={index}>
                  {name}
                </option>
              ))}
            </select>
          </label>
          {tool.description && <p>{tool.description}</p>}
          <strong>Input schema</strong>
          <pre>{tool.input_schema}</pre>
        </>
      )}
    </section>
  );
}

export function McpServerPage({
  model,
  connectionId,
  hasOAuth,
  onDisconnect,
  onBack,
}: {
  model: ReturnType<typeof useMcpConnections>;
  connectionId: string;
  hasOAuth: boolean;
  onDisconnect: () => void;
  onBack: () => void;
}) {
  const { request, write, busy, session } = useDashboard();
  const [list, setList] = useState<string>();
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => title.current?.focus(), []);
  const [disconnect, setDisconnect] = useState<string>();
  const [message, setMessage] = useState("");
  const [snapshot, setSnapshot] = useState<Discovery>();
  const [discovery, setDiscovery] = useState<{ key: string; error?: string }>();
  const [attempt, setAttempt] = useState(0);
  const { observe, refresh } = model;
  const row = model.connections.find((entry) => entry.id === connectionId);
  const revision = row?.revision;
  const canDiscover = revision !== undefined && row?.status !== "needs_authorization";
  const discoveryKey = JSON.stringify([connectionId, revision, session.actor, attempt]);
  const discovering = canDiscover && discovery?.key !== discoveryKey;
  const discoveryError = discovery?.key === discoveryKey ? discovery.error : undefined;

  function refreshTools() {
    setMessage("");
    setSnapshot(undefined);
    setAttempt((n) => n + 1);
  }

  useEffect(() => {
    if (!canDiscover || revision === undefined) return;
    const controller = new AbortController();
    request<{ tools: unknown }>(
      api + "/" + encodeURIComponent(connectionId) + "/discover",
      { revision },
      controller.signal,
    )
      .then((result) => {
        if (controller.signal.aborted) return;
        const tools = parsePreview(result.tools);
        if (new Set(tools.map((tool) => tool.name)).size !== tools.length)
          throw new Error("Duplicate tool names");
        setSnapshot({ actor: session.actor, revision, tools });
        setDiscovery({ key: discoveryKey });
        observe(connectionId, revision, tools.length ? "tools" : "empty");
      })
      .catch((error) => {
        if (!controller.signal.aborted) {
          refresh();
          setDiscovery({
            key: discoveryKey,
            error:
              error instanceof ApiError && error.status === 404
                ? "Tool discovery isn’t available on this Hoot server."
                : error instanceof ApiError && error.status >= 500
                  ? "Hoot could not load tools right now. Try again later."
                  : "Hoot could not load tools. Check the server URL and authentication, then retry.",
          });
        }
      });
    return () => controller.abort();
  }, [canDiscover, connectionId, discoveryKey, observe, refresh, request, revision, session.actor]);

  if (!row) return null;
  return (
    <div className="stack mcp-server">
      <button type="button" className="link mcp-back" disabled={busy} onClick={onBack}>
        ← Connections
      </button>
      {(() => {
        const preview =
          snapshot?.revision === row.revision &&
          snapshot.actor === session.actor &&
          row.status !== "needs_authorization"
            ? snapshot
            : undefined;
        return (
          <article className="stack" key={row.id} aria-label={row.display_name}>
            <div className="between mcp-server-title">
              <div className="row">
                <PluginMark name={row.display_name} icon={row.icon} />
                <div className="tight">
                  <h1 ref={title} tabIndex={-1}>
                    {row.display_name}
                  </h1>
                  <small className="muted">{row.endpoint}</small>
                </div>
              </div>
              <div className="actions">
                <StatusPill tone={mcpConnectionHealth(row).tone}>
                  {mcpConnectionHealth(row).label}
                </StatusPill>
                {canDiscover && disconnect !== row.id && (
                  <button className="button" disabled={busy || discovering} onClick={refreshTools}>
                    {discovering ? "Loading tools…" : "Refresh tools"}
                  </button>
                )}
                {disconnect !== row.id && row.status === "needs_authorization" && hasOAuth && (
                  <button
                    className="button"
                    disabled={busy}
                    onClick={() => {
                      setMessage("");
                      void write(async () => {
                        const { url, revision } = await request<{
                          url: unknown;
                          revision: unknown;
                        }>(api + "/" + encodeURIComponent(row.id) + "/oauth", {
                          revision: row.revision,
                        });
                        const target = httpsOAuthUrl(url, true);
                        // Starting sign-in leaves the saved connection as it is,
                        // so the receipt carries the revision that was sent.
                        if (!target || revision !== row.revision)
                          throw new Error("Invalid OAuth authorization receipt");
                        window.location.assign(target);
                      }).catch(() =>
                        setMessage(
                          "Hoot could not start OAuth sign-in. Review the registered app and try again.",
                        ),
                      );
                    }}
                  >
                    Authorize with OAuth
                  </button>
                )}
                {disconnect === row.id ? (
                  <>
                    <button
                      className="button"
                      disabled={busy}
                      onClick={() => setDisconnect(undefined)}
                    >
                      Keep server
                    </button>
                    <button
                      className="button"
                      disabled={busy}
                      onClick={() => {
                        setMessage("");
                        void write(async () => {
                          const receipt = await request<{ disconnected: boolean }>(
                            api + "/" + encodeURIComponent(row.id) + "/disconnect",
                            { revision: row.revision },
                          );
                          if (receipt.disconnected !== true)
                            throw new Error("Disconnect not confirmed");
                          model.remove(row.id);
                          setSnapshot(undefined);
                          setDisconnect(undefined);
                          onDisconnect();
                        }).catch(() =>
                          setMessage(
                            "Hoot could not confirm the disconnect. Reload before trying again.",
                          ),
                        );
                      }}
                    >
                      Confirm disconnect
                    </button>
                  </>
                ) : (
                  <button className="button" disabled={busy} onClick={() => setDisconnect(row.id)}>
                    Disconnect
                  </button>
                )}
              </div>
            </div>
            {message && <p role="status">{message}</p>}
            {discoveryError && <p role="status">{discoveryError}</p>}
            {canDiscover && row.shareable && (
              <McpChannels connection={row.id} name={row.display_name} list={list} />
            )}
            {canDiscover && !row.shareable && (
              <p>This server uses one person’s sign-in, so it can’t be shared with channels.</p>
            )}
            {canDiscover && disconnect !== row.id && (
              <McpTools
                key={row.id + ":" + row.revision + ":" + session.actor}
                path={api + "/" + encodeURIComponent(row.id) + "/tools"}
                revision={row.revision}
                version={preview}
                refreshing={discovering}
                onList={setList}
              >
                {preview && <ToolPreviewResults tools={preview.tools} />}
              </McpTools>
            )}
          </article>
        );
      })()}
    </div>
  );
}

type Header = { key: number; name: string; label: string; prefix?: string };
type Authentication = "headers" | "none" | "oauth";
type DraftSelection = McpStarter | "custom";

const customAuth: ReadonlyArray<{
  id: string;
  kind: Authentication;
  label: string;
  help?: string;
}> = [
  { id: "none", kind: "none", label: "No authentication" },
  { id: "headers", kind: "headers", label: "HTTP headers" },
  { id: "oauth", kind: "oauth", label: "OAuth" },
];

function ConfigureServer({
  starter,
  available,
  oauth,
  onBack,
  onSave,
}: {
  starter: DraftSelection;
  available: boolean;
  oauth: ReturnType<typeof useNativeMcpOAuth>;
  onBack: () => void;
  onSave: (row: Saved) => void;
}) {
  const { request, write, busy } = useDashboard();
  const oauthApps = oauth.data?.applications;
  const [inlineRegistration, setInlineRegistration] = useState(false);
  const [connectionName, setConnectionName] = useState(starter === "custom" ? "" : starter.name);
  const [endpoint, setEndpoint] = useState(
    starter === "custom" ? "" : (starter.endpoints[0]?.url ?? ""),
  );
  const choices = starter === "custom" ? customAuth : starter.auth;
  const [authId, setAuthId] = useState(
    () => choices.find((choice) => choice.kind !== "oauth")?.id ?? "",
  );
  const auth = choices.find((choice) => choice.id === authId)?.kind ?? "oauth";
  const reviewed = mcpEndpoint(endpoint);
  const oauthCandidates =
    oauthApps?.filter((app) => reviewed && new URL(app.resource).href === new URL(reviewed).href) ??
    [];
  const [oauthSelection, setOAuthSelection] = useState("");
  const oauthApp =
    oauthCandidates.find((app) => app.id === oauthSelection) ??
    (oauthCandidates.length === 1 ? oauthCandidates[0] : undefined);
  const [headers, setHeaders] = useState<Header[]>([{ key: 0, name: "", label: "Header value 1" }]);
  const [message, setMessage] = useState("");
  const nextHeader = useRef(1);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (!inlineRegistration) heading.current?.focus();
  }, [inlineRegistration]);
  const preset = starter === "custom" ? undefined : starter.auth.find((item) => item.id === authId);
  const fields: readonly Header[] =
    starter === "custom"
      ? headers
      : preset?.kind === "headers"
        ? preset.fields.map((field, key) => ({ key, ...field }))
        : [];
  const acceptsOAuth = choices.some((choice) => choice.kind === "oauth");

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!available || (auth === "oauth" && !oauthApp) || busy) return;
    setMessage("");
    const form = event.currentTarget;
    const values = new FormData(form);
    const location = mcpEndpoint(endpoint);
    const display_name = String(values.get("display_name") ?? "").trim();
    if (!location || !display_name) {
      setMessage(
        "Enter a name and an HTTPS server URL without embedded credentials, a query, or a fragment.",
      );
      return;
    }
    const credentials: Record<string, string> = Object.create(null) as Record<string, string>;
    const names: string[] = [];
    if (auth === "headers") {
      for (const field of fields) {
        const name = field.name.trim();
        const key = name.toLowerCase();
        const secret = String(values.get("secret-" + field.key) ?? "");
        const prefix = field.prefix ?? "";
        if (
          !headerName.test(name) ||
          blockedHeaders.has(key) ||
          names.includes(key) ||
          !secret.trim() ||
          [...secret].some((char) => char.charCodeAt(0) < 32 || char.charCodeAt(0) === 127) ||
          new TextEncoder().encode(prefix + secret).length > 4096
        ) {
          setMessage(
            "Use unique, valid auth headers and non-empty values. Reserved headers cannot be changed.",
          );
          return;
        }
        names.push(key);
        credentials[key] = prefix + secret;
      }
    }
    const input =
      auth === "none"
        ? { display_name, endpoint: location, auth: { kind: "none" } }
        : auth === "oauth"
          ? { display_name, endpoint: location, auth: { kind: "oauth_app", app_id: oauthApp?.id } }
          : { display_name, endpoint: location, auth: { kind: "headers", names }, credentials };
    for (const control of form.querySelectorAll<HTMLInputElement>('input[type="password"]'))
      control.value = "";
    void write(async () => {
      const result = await request<{ connection: unknown }>(api, input);
      onSave(savedConnection(result.connection));
    }).catch(() =>
      setMessage("Hoot could not confirm a save. Reload Connections before trying again."),
    );
  }

  if (inlineRegistration && reviewed) {
    return (
      <McpOAuthApps
        model={oauth}
        onBack={() => setInlineRegistration(false)}
        inline={{
          resource: reviewed,
          onRegistered: (app) => {
            setOAuthSelection(app.id);
            setInlineRegistration(false);
          },
        }}
      />
    );
  }

  return (
    <form
      className="stack mcp-setup-form"
      onSubmit={submit}
      onInput={() => message && setMessage("")}
    >
      <button className="link mcp-back" type="button" onClick={onBack} disabled={busy}>
        ← Back to MCP servers
      </button>
      <div className="row">
        {starter === "custom" ? (
          <Mark name="apps" />
        ) : (
          <PluginMark icon={starter.icon} name={starter.name} />
        )}
        <h3 tabIndex={-1} ref={heading}>
          {starter === "custom" ? "Custom MCP server" : starter.name}
        </h3>
      </div>
      {starter !== "custom" && (
        <a className="guide-link" href={starter.docsUrl} target="_blank" rel="noopener noreferrer">
          Provider setup guide ↗
        </a>
      )}
      <fieldset className="stack" disabled={busy}>
        <label>
          Connection name
          <input
            name="display_name"
            required
            maxLength={100}
            placeholder="Example: Team search"
            value={connectionName}
            onChange={(event) => setConnectionName(event.target.value)}
          />
        </label>
        {starter !== "custom" && starter.endpoints.length > 1 && (
          <label>
            Endpoint region
            <select value={endpoint} onChange={(e) => setEndpoint(e.target.value)}>
              {starter.endpoints.map((site) => (
                <option key={site.url} value={site.url}>
                  {site.label}
                </option>
              ))}
            </select>
          </label>
        )}
        <label>
          Server URL
          <input
            type="url"
            required
            maxLength={2048}
            value={endpoint}
            readOnly={starter !== "custom"}
            placeholder="https://example.com/mcp"
            onChange={(event) => setEndpoint(event.target.value)}
          />
        </label>
        <label>
          Authentication
          <select value={authId} onChange={(e) => setAuthId(e.target.value)}>
            {choices.map((item) => (
              <option
                key={item.id}
                value={item.id}
                disabled={item.kind === "oauth" && oauthApps === undefined}
              >
                {item.label}
                {item.kind === "oauth" && oauthApps === undefined ? " (not available yet)" : ""}
              </option>
            ))}
          </select>
        </label>
        {acceptsOAuth && oauthApps === undefined && (
          <small>OAuth sign-in for MCP servers is not available on this Hoot server.</small>
        )}
        {auth === "oauth" && oauthApps !== undefined && (
          <div className="tight">
            {!oauthCandidates.length && (
              <small>Add a public OAuth client for this exact server URL.</small>
            )}
            <button
              className="button"
              type="button"
              disabled={!reviewed}
              onClick={() => setInlineRegistration(true)}
            >
              Set up OAuth app
            </button>
          </div>
        )}
        {auth === "oauth" && oauthCandidates.length > 0 && (
          <label>
            Registered OAuth app
            <select
              value={oauthApp?.id ?? ""}
              required
              onChange={(event) => setOAuthSelection(event.target.value)}
            >
              {!oauthApp && <option value="">Choose an app</option>}
              {oauthCandidates.map((app) => (
                <option key={app.id} value={app.id}>
                  {app.display_name}
                </option>
              ))}
            </select>
          </label>
        )}
        {preset?.help && <small>{preset.help}</small>}
        {auth === "headers" &&
          fields.map((field, index) => (
            <div className="stack mcp-credential" key={field.key + ":" + authId + ":" + endpoint}>
              {starter === "custom" && (
                <label>
                  {"Header name " + (index + 1)}
                  <input
                    value={field.name}
                    placeholder={index ? "x-application-key" : "Authorization"}
                    required
                    maxLength={64}
                    autoComplete="off"
                    onChange={(e) => {
                      const name = e.target.value;
                      setHeaders((current) =>
                        current.map((item) => (item.key === field.key ? { ...item, name } : item)),
                      );
                    }}
                  />
                </label>
              )}
              <label>
                {starter === "custom" ? "Header value " + (index + 1) : field.label}
                <input
                  type="password"
                  name={"secret-" + field.key}
                  required
                  autoComplete="new-password"
                  maxLength={4096}
                  spellCheck={false}
                />
              </label>
              {starter !== "custom" && (
                <small>
                  {field.name}
                  {field.prefix ? " · " + field.prefix.trim() + " added automatically" : ""}
                </small>
              )}
              {starter === "custom" && headers.length > 1 && (
                <button
                  className="link mcp-back"
                  type="button"
                  onClick={() =>
                    setHeaders((current) => current.filter((item) => item.key !== field.key))
                  }
                >
                  {"Remove header " + (index + 1)}
                </button>
              )}
            </div>
          ))}
        {auth === "headers" && starter === "custom" && headers.length < maxHeaders && (
          <button
            className="button mcp-back"
            type="button"
            onClick={() => {
              const key = nextHeader.current++;
              setHeaders([...headers, { key, name: "", label: "Header value " + (key + 1) }]);
            }}
          >
            Add header
          </button>
        )}
        <p className="muted">
          Saving stores this configuration. It doesn’t test the server, discover tools, or grant
          channel access.
        </p>
        {message && <p role="alert">{message}</p>}
        {!available && <p role="status">Saving MCP server settings isn’t available right now.</p>}
        <button className="button primary" disabled={!available || (auth === "oauth" && !oauthApp)}>
          Save server settings
        </button>
      </fieldset>
    </form>
  );
}

export function McpDirectory({
  initialStarter,
  available,
  oauth,
  onManageOAuth,
  onBack,
  onSave,
}: {
  /** Opens this starter's setup once the catalog loads, e.g. for a replaced app. */
  initialStarter?: string;
  available: boolean;
  oauth: ReturnType<typeof useNativeMcpOAuth>;
  onManageOAuth: () => void;
  onBack: () => void;
  onSave: (row: Saved) => void;
}) {
  const { request } = useDashboard();
  const [directory, setDirectory] = useState<readonly McpStarter[]>();
  const [directoryError, setDirectoryError] = useState(false);
  const [directoryAttempt, setDirectoryAttempt] = useState(0);
  const [selection, setSelection] = useState<DraftSelection>();
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState(pageSize);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    const controller = new AbortController();
    request<{ starters: unknown }>("apps/mcp-starters", undefined, controller.signal)
      .then((body) => {
        if (!Array.isArray(body?.starters)) throw new Error("Invalid MCP starter catalog");
        if (controller.signal.aborted) return;
        const starters = validateMcpDirectory(body.starters);
        setDirectory(starters);
        const initial = initialStarter && starters.find((entry) => entry.id === initialStarter);
        if (initial) setSelection((current) => current ?? initial);
      })
      .catch(() => {
        if (!controller.signal.aborted) setDirectoryError(true);
      });
    return () => controller.abort();
  }, [request, directoryAttempt, initialStarter]);
  useEffect(() => {
    if (!selection) heading.current?.focus();
  }, [selection]);
  if (selection)
    return (
      <ConfigureServer
        starter={selection}
        available={available}
        oauth={oauth}
        onBack={() => setSelection(undefined)}
        onSave={onSave}
      />
    );
  const needle = query.trim().toLowerCase();
  const matches = (directory ?? []).filter((entry) =>
    [entry.name, entry.summary, entry.id, entry.category].some((text) =>
      text?.toLowerCase().includes(needle),
    ),
  );
  return (
    <section className="stack" aria-label="MCP server directory">
      <button className="link mcp-back" type="button" onClick={onBack}>
        ← All connections
      </button>
      <div className="stack mcp-intro">
        <h3 ref={heading} tabIndex={-1}>
          Starter servers
        </h3>
        <p>Start with a known endpoint, or add a custom server. No app package needed.</p>
      </div>
      <SearchField
        label="Search MCP servers"
        placeholder="Find a starter server"
        value={query}
        onChange={(value) => {
          setQuery(value);
          setLimit(pageSize);
        }}
      />
      <div className="stack mcp-directory-list">
        {matches.slice(0, limit).map((entry) => (
          <button
            className="button mcp-starter"
            key={entry.id}
            type="button"
            onClick={() => setSelection(entry)}
            aria-label={"Set up " + entry.name}
          >
            <PluginMark icon={entry.icon} name={entry.name} />
            <span className="tight">
              <strong>{entry.name}</strong>
              <small>{entry.summary}</small>
            </span>
            <span aria-hidden="true">›</span>
          </button>
        ))}
        {directoryError && (
          <div className="row">
            <p role="alert">Could not load starter servers. You can still add a custom server.</p>
            <button
              className="button"
              type="button"
              onClick={() => {
                setDirectoryError(false);
                setDirectoryAttempt((attempt) => attempt + 1);
              }}
            >
              Retry
            </button>
          </div>
        )}
        {!directory && !directoryError && <p role="status">Loading starter servers…</p>}
        {directory && !matches.length && (
          <p>No starter server matches. You can still add a custom server.</p>
        )}
        {matches.length > limit && (
          <button className="button" type="button" onClick={() => setLimit(limit + pageSize)}>
            Show more servers
          </button>
        )}
      </div>
      <button
        className="button primary connections-service"
        type="button"
        onClick={() => setSelection("custom")}
      >
        <span aria-hidden="true">＋</span>
        <span>Add a custom MCP server</span>
        <span aria-hidden="true">›</span>
      </button>
      {oauth.data !== undefined && (
        <button className="link mcp-back" type="button" onClick={onManageOAuth}>
          Manage MCP OAuth apps
        </button>
      )}
    </section>
  );
}
