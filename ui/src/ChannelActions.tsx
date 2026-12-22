import { useEffect, useState } from "react";
import { Notice, useDashboard } from "./shared";
import type { Channel } from "./types";

type Review = { version: string; available: string[]; allow_all: boolean; tools: string[] };

export function ChannelActions({ channel }: { channel: Channel }) {
  const [open, setOpen] = useState(false);
  if (!open)
    return (
      <button className="button" type="button" onClick={() => setOpen(true)}>
        Review write approvals
      </button>
    );
  return <Editor channel={channel} />;
}
function Editor({ channel }: { channel: Channel }) {
  const { request, busy } = useDashboard();
  const [review, setReview] = useState<Review>();
  const [allowAll, setAllowAll] = useState(false);
  const [tools, setTools] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<unknown>();
  useEffect(() => {
    let live = true;
    request<Review>("channel/actions", { channel: channel.id })
      .then((r) => {
        if (live) {
          setReview(r);
          setAllowAll(r.allow_all);
          setTools(r.tools);
        }
      })
      .catch((e) => {
        if (live) setError(e);
      });
    return () => {
      live = false;
    };
  }, [request, channel.id]);
  async function save() {
    setSaving(true);
    setError(undefined);
    try {
      const r = await request<Review>("channel/actions", {
        channel: channel.id,
        version: review?.version,
        allow_all: allowAll,
        tools: allowAll ? [] : tools,
      });
      setReview(r);
      setAllowAll(r.allow_all);
      setTools(r.tools);
      setSaved(true);
    } catch (e) {
      setError(e);
    } finally {
      setSaving(false);
    }
  }
  function change(next: string[]) {
    setTools(next);
    setSaved(false);
  }
  if (!review) return <Notice error={error} message={error ? "" : "Loading approval settings…"} />;
  if (!review.available.length) return <small>No write tools are shared with this channel.</small>;
  // Approved hosted MCP writes ask unless listed here, whatever the default.
  const native = review.available.some((tool) => tool.startsWith("native-mcp/"));
  const unchanged =
    allowAll === review.allow_all &&
    (allowAll || JSON.stringify([...tools].sort()) === JSON.stringify([...review.tools].sort()));
  return (
    <fieldset className="stack" disabled={busy || saving}>
      <legend>Write approvals · #{channel.name}</legend>
      <p>
        Hoot can run tools this channel already has write access to without asking first. Changing
        this policy does not grant any new access.
      </p>
      <label className="row">
        <input
          type="checkbox"
          style={{ width: "auto" }}
          checked={!allowAll}
          onChange={(e) => {
            setAllowAll(!e.target.checked);
            change([]);
          }}
        />
        Require confirmation for writes
      </label>
      {!allowAll && <small>Optional: allow specific tools without confirmation.</small>}
      {native && (
        <small>
          Approved hosted MCP writes (<code>native-mcp/…</code>) always ask for confirmation unless
          you require confirmation above and list them here.
        </small>
      )}
      {!allowAll &&
        review.available.map((tool) => (
          <label key={tool} className="row">
            <input
              type="checkbox"
              style={{ width: "auto" }}
              checked={tools.includes(tool)}
              onChange={(e) =>
                change(e.target.checked ? [...tools, tool] : tools.filter((t) => t !== tool))
              }
            />
            <code>{tool}</code>
          </label>
        ))}
      {(allowAll || tools.length > 0) && (
        <strong>
          Tools can act only within the channel’s grants. Allowing a dispatcher without confirmation
          covers its permitted remote actions.
        </strong>
      )}
      <small>
        A change to channel access or a plugin version clears individual exceptions. This channel’s
        confirmation setting stays in effect.
      </small>
      <button type="button" className="button" disabled={unchanged} onClick={save}>
        Save write approvals
      </button>
      <Notice error={error} message={saved ? "Write approvals saved." : ""} />
    </fieldset>
  );
}
