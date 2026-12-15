import { useEffect, useState } from "react";
import { Notice, useDashboard } from "./shared";
import type { Channel } from "./types";

type Review = { version: string; available: string[]; tools: string[] };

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
        tools,
      });
      setReview(r);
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
  const all = review.available.every((t) => tools.includes(t));
  return (
    <fieldset className="stack" disabled={busy || saving}>
      <legend>Write approvals · #{channel.name}</legend>
      <p>
        By default, the requester approves each change privately. Everyone in this channel can run
        checked tools without confirmation. Read access stays unchanged.
      </p>
      <label className="row">
        <input
          type="checkbox"
          style={{ width: "auto" }}
          checked={all}
          onChange={(e) => change(e.target.checked ? review.available : [])}
        />
        Allow all current write tools without approval
      </label>
      {review.available.map((tool) => (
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
      {tools.length > 0 && (
        <strong>
          Any arguments are allowed within the existing grants. Selecting a dispatcher allows every
          remote action it can reach.
        </strong>
      )}
      <small>
        Changes to channel access or plugin versions reset these exceptions. Clear all checkboxes to
        restore approvals.
      </small>
      <button
        type="button"
        className="button"
        disabled={JSON.stringify([...tools].sort()) === JSON.stringify([...review.tools].sort())}
        onClick={save}
      >
        Save write approvals
      </button>
      <Notice error={error} message={saved ? "Write approvals saved." : ""} />
    </fieldset>
  );
}
