import { useEffect, useId, useRef, useState } from "react";
import { ApiError, client } from "./api";
import { StatusPill } from "./controls";
import { nativeId } from "./McpOAuthApps";

type Rule = {
  mode?: "inherit" | "allowlist" | "block_all";
  restricted?: boolean;
  origins?: string[];
};
type Policy = { workspace?: Rule; channel?: Rule };
type Grant = { id: string; approval: string; connection: string; writes: boolean };
type Connection = { id: string; revision: number; name: string; origin: string };
type Candidate = Connection & { approval: string; reads: number; writes: number };
type Loaded = {
  scopeRevision: number | null;
  grants: Grant[];
  candidates: Candidate[];
  connections: Connection[];
  listFailed: boolean;
};
type Network = "workspace_block" | "channel_block" | "unknown" | "permitted";

const apps = "apps/mcp-connections";
// The server's limit on connections shared with one channel.
const maxGrants = 16;

function scopeRevision(value: unknown): number | null {
  if (value === null) return null;
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0)
    throw new Error("Invalid native channel scope");
  return value;
}

function grantList(value: unknown): Grant[] {
  if (!Array.isArray(value) || value.length > maxGrants)
    throw new Error("Invalid native channel grants");
  const grants = value.map((row) => grantRecord(row));
  const unique = (key: "id" | "connection" | "approval") =>
    new Set(grants.map((grant) => grant?.[key])).size === grants.length;
  if (
    grants.some((grant) => !grant) ||
    !unique("id") ||
    !unique("connection") ||
    !unique("approval")
  )
    throw new Error("Invalid native channel grants");
  return grants as Grant[];
}

function grantRecord(value: unknown): Grant | null {
  if (value === null) return null;
  if (!value || typeof value !== "object") throw new Error("Invalid native channel grant");
  const row = value as Partial<Grant>;
  if (
    typeof row.id !== "string" ||
    !nativeId.test(row.id) ||
    typeof row.approval !== "string" ||
    !nativeId.test(row.approval) ||
    typeof row.connection !== "string" ||
    !nativeId.test(row.connection) ||
    (row.writes !== undefined && typeof row.writes !== "boolean")
  )
    throw new Error("Invalid native channel grant");
  // Older servers don't report the write switch; they never run writes.
  return {
    id: row.id,
    approval: row.approval,
    connection: row.connection,
    writes: row.writes === true,
  };
}

function sharedConnection(value: unknown): Connection | undefined {
  if (!value || typeof value !== "object") return undefined;
  const row = value as Partial<{
    id: string;
    revision: number;
    display_name: string;
    endpoint: string;
    auth: { kind?: string };
  }>;
  if (
    (row.auth?.kind !== "headers" && row.auth?.kind !== "none") ||
    typeof row.id !== "string" ||
    !nativeId.test(row.id) ||
    typeof row.revision !== "number" ||
    !Number.isSafeInteger(row.revision) ||
    row.revision < 0 ||
    typeof row.display_name !== "string" ||
    !row.display_name.trim() ||
    row.display_name.length > 100 ||
    typeof row.endpoint !== "string" ||
    row.endpoint.length > 2048
  )
    return undefined;
  try {
    const endpoint = new URL(row.endpoint);
    if (
      endpoint.protocol !== "https:" ||
      endpoint.username ||
      endpoint.password ||
      endpoint.port ||
      endpoint.search ||
      endpoint.hash
    )
      return undefined;
    return { id: row.id, revision: row.revision, name: row.display_name, origin: endpoint.origin };
  } catch {
    return undefined;
  }
}

function readApproval(value: unknown, connection: Connection): Candidate | undefined {
  if (!value || typeof value !== "object") return undefined;
  const row = value as Partial<{
    id: string;
    revision: number;
    read_count: number;
    tool_count: number;
  }>;
  if (
    typeof row.id !== "string" ||
    !nativeId.test(row.id) ||
    row.revision !== connection.revision ||
    typeof row.read_count !== "number" ||
    !Number.isSafeInteger(row.read_count) ||
    row.read_count < 1 ||
    row.read_count > 512
  )
    return undefined;
  const writes =
    typeof row.tool_count === "number" &&
    Number.isSafeInteger(row.tool_count) &&
    row.tool_count >= row.read_count &&
    row.tool_count <= 512
      ? row.tool_count - row.read_count
      : 0;
  return { ...connection, approval: row.id, reads: row.read_count, writes };
}

// Only describe the origin restrictions returned by the access resolver.
// Hoot still checks eligibility, credentials and network policy when a run calls it.
function networkFor(origin: string | undefined, policy: Policy | undefined): Network {
  const { workspace, channel } = policy ?? {};
  if (channel?.mode === "block_all") return "channel_block";
  if (!origin) return "unknown";
  if (
    workspace?.restricted === true &&
    Array.isArray(workspace.origins) &&
    !workspace.origins.includes(origin)
  )
    return "workspace_block";
  if (
    channel?.mode === "allowlist" &&
    Array.isArray(channel.origins) &&
    !channel.origins.includes(origin)
  )
    return "channel_block";
  const workspaceVerified =
    workspace?.restricted === false ||
    (workspace?.restricted === true && Array.isArray(workspace.origins));
  const channelVerified =
    channel?.mode === "inherit" ||
    (channel?.mode === "allowlist" && Array.isArray(channel.origins));
  return workspaceVerified && channelVerified ? "permitted" : "unknown";
}

function status(network: Network): string {
  if (network === "workspace_block") return "Blocked by workspace network rules";
  if (network === "channel_block") return "Blocked by channel network rules";
  if (network === "permitted") return "Permitted by current network rules";
  return "Network access could not be verified";
}

export function NativeMcpChannelAccess({
  channel,
  csrf,
  policy,
  onDenied,
}: {
  channel: string;
  csrf: string;
  policy?: Policy;
  onDenied: (error: unknown) => void;
}) {
  const path = "channels/" + encodeURIComponent(channel) + "/native-mcp";
  const [data, setData] = useState<Loaded>();
  const [unavailable, setUnavailable] = useState(false);
  const [failed, setFailed] = useState(false);
  const [loading, setLoading] = useState(true);
  const [attempt, setAttempt] = useState(0);
  const [selected, setSelected] = useState<string>();
  const [allowWrites, setAllowWrites] = useState(false);
  const [busy, setBusy] = useState(false);
  const [stale, setStale] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const mutation = useRef<AbortController>(null);
  const denied = useRef(onDenied);
  const group = useId();
  useEffect(() => {
    denied.current = onDenied;
  }, [onDenied]);
  useEffect(() => () => mutation.current?.abort(), []);
  useEffect(() => {
    const controller = new AbortController();
    const request = client(controller.signal, csrf);
    void (async () => {
      let grantLoaded = false;
      try {
        const result = await request<{ scope_revision: unknown; grants: unknown }>(path);
        const revision = scopeRevision(result.scope_revision);
        const grants = grantList(result.grants);
        if (revision === null && grants.length)
          throw new Error("An inactive channel cannot have a native grant");
        if (controller.signal.aborted) return;
        // Revocation of a known grant is available even if Apps catalog data fails.
        grantLoaded = true;
        setData({
          scopeRevision: revision,
          grants,
          candidates: [],
          connections: [],
          listFailed: false,
        });
        if (revision === null) return;
        const inventory = await request<{ connections: unknown[] }>(apps);
        if (!Array.isArray(inventory.connections) || inventory.connections.length > 64)
          throw new Error("Invalid native connection inventory");
        const connections = inventory.connections
          .map(sharedConnection)
          .filter((row): row is Connection => !!row);
        const candidates: Candidate[] = [];
        let listFailed = false;
        for (let offset = 0; offset < connections.length; offset += 6) {
          const chunk = await Promise.all(
            connections.slice(offset, offset + 6).map(async (row) => {
              try {
                const { approval } = await request<{ approval: unknown }>(
                  apps + "/" + encodeURIComponent(row.id) + "/approval",
                );
                return readApproval(approval, row);
              } catch {
                if (!controller.signal.aborted) listFailed = true;
                return undefined;
              }
            }),
          );
          if (controller.signal.aborted) return;
          for (const item of chunk) if (item) candidates.push(item);
        }
        if (!controller.signal.aborted)
          setData((previous) => previous && { ...previous, connections, candidates, listFailed });
      } catch (err) {
        if (controller.signal.aborted) return;
        if (grantLoaded) {
          setData((previous) => previous && { ...previous, listFailed: true });
          return;
        }
        if (err instanceof ApiError && err.status === 404) {
          // A rolling deployment may not expose channel MCP settings yet.
          setUnavailable(true);
        } else if (err instanceof ApiError && err.status === 403) {
          denied.current(err);
        }
        setFailed(true);
      } finally {
        if (!controller.signal.aborted) setLoading(false);
      }
    })();
    return () => controller.abort();
  }, [attempt, csrf, path]);

  function refresh() {
    setData(undefined);
    setFailed(false);
    setLoading(true);
    setStale(false);
    setSelected(undefined);
    setAllowWrites(false);
    setError("");
    setNotice("");
    setAttempt((n) => n + 1);
  }

  const grants = data?.grants ?? [];
  const connectionOf = (grant: Grant) =>
    data?.connections.find((row) => row.id === grant.connection);
  const candidateOf = (grant: Grant) =>
    data?.candidates.find((row) => row.approval === grant.approval);
  // A connection already shared here is changed through its own grant.
  const available = (data?.candidates ?? []).filter(
    (row) => !grants.some((grant) => grant.connection === row.id),
  );
  const choice = available.find((row) => row.approval === selected);
  const canEnable =
    data?.scopeRevision != null &&
    grants.length < maxGrants &&
    !loading &&
    !stale &&
    !failed &&
    !!choice &&
    networkFor(choice.origin, policy) === "permitted";

  // With `current`, this removes that grant (approval null) or toggles its
  // write switch; without it, this shares the chosen approval as a new grant.
  // Every other grant of the channel is left as it is.
  async function change(current: Grant | null, approval: string | null, writes?: boolean) {
    const toggle = writes !== undefined;
    if (
      mutation.current ||
      busy ||
      stale ||
      !data ||
      data.scopeRevision === null ||
      (current
        ? !grants.some((grant) => grant.id === current.id) ||
          (toggle
            ? approval !== current.approval || (writes && !candidateOf(current)?.writes)
            : approval !== null)
        : approval === null || toggle || !canEnable || approval !== choice?.approval)
    )
      return;
    const write = toggle ? writes : approval !== null && allowWrites && !!choice?.writes;
    setBusy(true);
    setNotice("");
    setError("");
    const controller = new AbortController();
    mutation.current = controller;
    try {
      const result = await client(controller.signal, csrf)<{
        scope_revision: unknown;
        grant: unknown;
        grants: unknown;
      }>(path, {
        expected_scope_revision: data.scopeRevision,
        expected_grant: current?.id ?? null,
        approval,
        ...(write ? { writes: true } : {}),
      });
      if (scopeRevision(result.scope_revision) !== data.scopeRevision)
        throw new Error("Native channel access result changed channel scope");
      const next = grantRecord(result.grant);
      const all = grantList(result.grants);
      const others = grants.filter((grant) => grant.id !== current?.id);
      if (
        (approval === null
          ? next !== null
          : !next ||
            next.approval !== approval ||
            next.connection !== (current ? current.connection : choice?.id) ||
            next.writes !== write ||
            !all.some((grant) => grant.id === next.id)) ||
        all.some((grant) => grant.id === current?.id) ||
        !others.every((grant) => all.some((row) => row.id === grant.id))
      )
        throw new Error("Native channel access result did not match the request");
      if (!controller.signal.aborted) {
        setData((previous) => (previous ? { ...previous, grants: all } : previous));
        setSelected(undefined);
        setAllowWrites(false);
        setNotice(
          toggle
            ? write
              ? "Approved writes allowed. Each one asks the requester to confirm unless this channel’s write approvals list it."
              : "Approved writes turned off for this connection."
            : next
              ? "Hosted MCP connection shared with this channel."
              : "Hosted MCP connection removed from this channel.",
        );
      }
    } catch (err) {
      if (controller.signal.aborted) return;
      if (err instanceof ApiError && err.status === 403) denied.current(err);
      setStale(true);
      setSelected(undefined);
      setError(
        err instanceof ApiError && err.status === 409
          ? "This channel’s MCP access changed elsewhere. Refresh access before trying again."
          : "Hoot could not confirm this change. Refresh access before trying again.",
      );
    } finally {
      if (!controller.signal.aborted) setBusy(false);
      if (mutation.current === controller) mutation.current = null;
    }
  }

  if (unavailable && !data) return null;
  return (
    <section className="panel pad stack channel-native-mcp" aria-label="Hosted MCP reads">
      <div className="between actions">
        <h2>Hosted MCP reads</h2>
        <StatusPill tone={grants.length && !stale ? "accent" : "neutral"}>
          {stale || (!data && failed)
            ? "Access not verified"
            : loading && !data
              ? "Checking access"
              : data?.scopeRevision === null
                ? "Channel inactive"
                : grants.length
                  ? "Read access configured"
                  : "Not configured"}
        </StatusPill>
      </div>
      <p className="muted">
        Share one or more reviewed workspace MCP servers. Each is shared and removed on its own.
        Only tools explicitly marked read-only can be used for reads. Network rules above still
        apply.
      </p>
      {notice && <p role="status">{notice}</p>}
      {error && <p role="alert">{error}</p>}
      {(stale || failed || data?.listFailed) && (
        <button className="button mcp-back" disabled={busy || loading} onClick={refresh}>
          Refresh MCP access
        </button>
      )}
      {grants.map((grant) => {
        const connection = connectionOf(grant);
        const granted = candidateOf(grant);
        const name = connection?.name ?? "Configured MCP server";
        return (
          <div className="stack divider" key={grant.id}>
            <div className="between actions">
              <div className="tight">
                <strong>{name}</strong>
                {connection && <small>{connection.origin}</small>}
                <small className="muted">
                  {stale
                    ? "Refresh to check the current grant"
                    : status(networkFor(connection?.origin, policy))}
                </small>
              </div>
              <button
                className="button"
                aria-label={`Disable hosted MCP reads for ${name}`}
                disabled={busy || stale}
                onClick={() => void change(grant, null)}
              >
                Disable hosted MCP reads
              </button>
            </div>
            {(grant.writes || !!granted?.writes) && (
              <div className="between actions">
                <div className="tight">
                  <strong>
                    {grant.writes ? "Approved writes allowed" : "Approved writes not allowed"}
                  </strong>
                  <small className="muted">
                    Writes run as the connection’s shared account. Each one asks the requester to
                    confirm the exact call unless this channel’s write approvals list it, and every
                    write asks after the turn has read MCP data.
                  </small>
                </div>
                <button
                  className="button"
                  aria-label={`${grant.writes ? "Turn off approved writes" : "Allow approved writes"} for ${name}`}
                  disabled={busy || stale}
                  onClick={() => void change(grant, grant.approval, !grant.writes)}
                >
                  {grant.writes ? "Turn off approved writes" : "Allow approved writes"}
                </button>
              </div>
            )}
          </div>
        );
      })}
      {!grants.length && loading && <p role="status">Checking reviewed MCP servers…</p>}
      {!grants.length && !loading && failed && <p role="alert">MCP access could not be loaded.</p>}
      {!loading && data?.scopeRevision === null && (
        <p>Activate this channel before enabling hosted MCP reads.</p>
      )}
      {!loading && !failed && !stale && data?.scopeRevision != null && (
        <>
          {data.listFailed && (
            <p>Some catalog reviews couldn’t be verified. Only verified choices are shown.</p>
          )}
          {grants.length >= maxGrants ? (
            <p>This channel shares the most MCP servers allowed. Remove one to share another.</p>
          ) : !available.length ? (
            !grants.length && (
              <p>
                No eligible catalogs. In Connections, review a shared header or keyless MCP server
                and mark the tools verified as read-only. Personal OAuth is not available for
                channel-wide reads.
              </p>
            )
          ) : (
            <>
              <fieldset className="stack" disabled={busy}>
                <legend>
                  {grants.length ? "Share another reviewed server" : "Choose a reviewed server"}
                </legend>
                {available.map((candidate) => {
                  const network = networkFor(candidate.origin, policy);
                  return (
                    <label className="row divider channel-native-choice" key={candidate.approval}>
                      <input
                        type="radio"
                        name={group}
                        value={candidate.approval}
                        checked={selected === candidate.approval}
                        disabled={network !== "permitted"}
                        onChange={() => {
                          setSelected(candidate.approval);
                          setAllowWrites(false);
                        }}
                      />
                      <span className="tight">
                        <strong>{candidate.name}</strong>
                        <small>
                          {candidate.origin} · {candidate.reads}{" "}
                          {candidate.reads === 1 ? "read-only tool" : "read-only tools"}
                          {candidate.writes > 0 &&
                            ` · ${candidate.writes} approved ${candidate.writes === 1 ? "write" : "writes"}`}
                        </small>
                        {network !== "permitted" && <small>{status(network)}</small>}
                      </span>
                    </label>
                  );
                })}
              </fieldset>
              {!!choice?.writes && (
                <label className="row">
                  <input
                    type="checkbox"
                    checked={allowWrites}
                    disabled={busy}
                    onChange={(event) => setAllowWrites(event.target.checked)}
                  />
                  <span>
                    Also allow approved writes. They run as the connection’s shared account and ask
                    the requester to confirm unless this channel’s write approvals list them.
                  </span>
                </label>
              )}
              <button
                className="button primary mcp-back"
                disabled={busy || !canEnable}
                onClick={() => choice && void change(null, choice.approval)}
              >
                Enable hosted MCP reads
              </button>
            </>
          )}
        </>
      )}
    </section>
  );
}
