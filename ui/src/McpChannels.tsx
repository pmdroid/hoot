import { useEffect, useState } from "react";
import { ApiError } from "./api";
import { grantList, scopeRevision, type Grant } from "./NativeMcpChannelAccess";
import { useDashboard } from "./shared";

type Access = { scope: number | null; grant?: Grant } | { error: string };

const pathOf = (channel: string) => "channels/" + encodeURIComponent(channel) + "/native-mcp";

/** Which channels can use one server. `list` is the id of its saved tools. */
export function McpChannels({
  connection,
  name,
  list,
}: {
  connection: string;
  name: string;
  list: string | undefined;
}) {
  const { request, write, busy, settings } = useDashboard();
  const channels = settings.channels ?? [];
  const ids = channels.map((channel) => channel.id).join(",");
  const [access, setAccess] = useState<Record<string, Access>>({});
  const [reload, setReload] = useState(0);
  const [notice, setNotice] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    async function load(channel: string) {
      let next: Access;
      try {
        const value = await request<{ scope_revision: unknown; grants: unknown }>(
          pathOf(channel),
          undefined,
          controller.signal,
        );
        next = {
          scope: scopeRevision(value.scope_revision),
          grant: grantList(value.grants).find((grant) => grant.connection === connection),
        };
      } catch (error) {
        next = {
          error:
            error instanceof ApiError && error.status === 403
              ? "Only members of this channel can change it"
              : "Could not be checked",
        };
      }
      if (!controller.signal.aborted) setAccess((old) => ({ ...old, [channel]: next }));
    }
    void (async () => {
      const pending = ids ? ids.split(",") : [];
      while (pending.length && !controller.signal.aborted)
        await Promise.all(pending.splice(0, 6).map(load));
    })();
    return () => controller.abort();
  }, [ids, connection, request, reload]);

  function change(channel: { id: string; name: string }, scope: number, grant?: Grant) {
    setNotice("");
    void write(async () => {
      const value = await request<{ scope_revision: unknown; grants: unknown }>(
        pathOf(channel.id),
        {
          expected_scope_revision: scope,
          expected_grant: grant?.id ?? null,
          approval: grant ? null : list,
        },
      );
      const next = grantList(value.grants).find((row) => row.connection === connection);
      if (!next !== !!grant) throw new Error("Channel access did not match the request");
      setAccess((old) => ({
        ...old,
        [channel.id]: { scope: scopeRevision(value.scope_revision), grant: next },
      }));
      setNotice(
        next ? `#${channel.name} can use ${name}.` : `#${channel.name} can’t use ${name} anymore.`,
      );
    }).catch((error: unknown) => {
      setNotice(
        error instanceof ApiError && error.status === 400
          ? error.message
          : "That change wasn’t saved. The current channels are shown again.",
      );
      setReload((n) => n + 1);
    });
  }

  return (
    <section className="panel pad stack" aria-label="Channels">
      <div className="tight">
        <h2>Channels</h2>
        <p className="muted">Turn on the channels that can use this server.</p>
      </div>
      {notice && <p role="status">{notice}</p>}
      {!channels.length && <p>No channels are set up yet.</p>}
      <div className="mcp-rows">
        {channels.map((channel) => {
          const state = access[channel.id];
          const ready = state && !("error" in state) ? state : undefined;
          const note =
            state && "error" in state ? state.error : ready?.scope === null ? "Paused" : undefined;
          return (
            <label className="mcp-row" key={channel.id}>
              <span>
                <strong>#{channel.name}</strong>
                {note && <small className="muted">{note}</small>}
              </span>
              <span className="toggle">
                <input
                  type="checkbox"
                  role="switch"
                  aria-label={`Use in #${channel.name}`}
                  checked={!!ready?.grant}
                  disabled={busy || !ready || ready.scope === null || (!ready.grant && !list)}
                  onChange={() =>
                    ready && ready.scope !== null && change(channel, ready.scope, ready.grant)
                  }
                />
              </span>
            </label>
          );
        })}
      </div>
    </section>
  );
}
