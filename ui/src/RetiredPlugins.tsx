import { useState } from "react";
import { StatusPill } from "./controls";
import { appName } from "./appPresentation";
import { Notice, PluginMark, useDashboard } from "./shared";
import type { PluginIcon } from "./setup";

/** An installed bundled plugin that this Hoot build no longer includes. */
export type RetiredPlugin = {
  plugin: string;
  name?: string | null;
  icon?: PluginIcon | null;
  revision: number;
  state: string;
  channels: string[];
  stored: boolean;
  replacement?: { id: string; name: string; docsUrl: string; icon?: PluginIcon | null } | null;
};

/**
 * Bundled integrations that moved to native MCP connections. Hoot keeps their
 * stored settings, credentials and channel grants until an admin uninstalls
 * them here, and never copies them into a native connection.
 */
export function RetiredPlugins({
  items,
  canManage,
  onAdd,
  onChanged,
}: {
  items?: RetiredPlugin[];
  canManage: boolean;
  onAdd: (starter: string) => void;
  onChanged: () => void;
}) {
  const { request, write, busy, settings } = useDashboard();
  const [error, setError] = useState<unknown>();
  const [message, setMessage] = useState("");
  if (!items?.length) return null;
  const channelLabel = (id: string) => {
    const name = settings.channels?.find((channel) => channel.id === id)?.name;
    return name ? "#" + name : "a Slack channel";
  };
  return (
    <section className="stack" aria-labelledby="retired-plugins-title">
      <h2 id="retired-plugins-title">Replaced integrations</h2>
      <p>
        These apps are no longer included with Hoot. Their tools are not offered in any channel. Add
        the native MCP connection as a shared account, then uninstall the old app to delete its
        saved credentials and channel access.
      </p>
      {error != null && <Notice error={error} />}
      {message && <p role="status">{message}</p>}
      <div className="connections-list">
        {items.map((item) => {
          const name = item.name || appName(item.plugin);
          const replacement = item.replacement;
          return (
            <section key={item.plugin} className="panel connection-row" aria-label={name}>
              <PluginMark name={name} icon={item.icon ?? replacement?.icon} />
              <div className="connection-name">
                <h2>{name}</h2>
                <small>
                  {replacement
                    ? "Moved to a native MCP connection. Its channel access was not copied."
                    : "Removed from this Hoot build."}
                </small>
                {item.channels.length > 0 && (
                  <small className="connection-category">
                    Previously shared with {item.channels.map(channelLabel).join(", ")}
                  </small>
                )}
              </div>
              <small>{item.stored ? "Saved credentials kept" : "Nothing saved"}</small>
              <StatusPill tone="warn">
                {replacement ? "Replaced by native MCP" : "No longer included"}
              </StatusPill>
              <div className="actions">
                {replacement && canManage && (
                  <button
                    className="button primary"
                    disabled={busy}
                    onClick={() => onAdd(replacement.id)}
                  >
                    Add {replacement.name} connection
                  </button>
                )}
                {replacement && (
                  <a
                    className="guide-link"
                    href={replacement.docsUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                  >
                    {replacement.name} MCP setup guide
                  </a>
                )}
                {canManage && (
                  <button
                    className="button"
                    disabled={busy}
                    onClick={() => {
                      if (
                        !window.confirm(
                          "Uninstall " +
                            name +
                            "? This deletes its saved settings, credentials and channel access. Native MCP connections are not affected.",
                        )
                      )
                        return;
                      setError(undefined);
                      setMessage("");
                      void write(async () => {
                        await request("apps/retired", {
                          plugin: item.plugin,
                          revision: item.revision,
                        });
                        setMessage(name + " was uninstalled.");
                        onChanged();
                      }).catch(setError);
                    }}
                  >
                    Uninstall
                  </button>
                )}
              </div>
            </section>
          );
        })}
      </div>
    </section>
  );
}
