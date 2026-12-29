import { useCallback, useEffect, useState, type ChangeEvent, type FormEvent } from "react";
import { ApiError, client } from "./api";
import { StatusPill } from "./controls";

type SkillMeta = {
  id: string;
  channel: string;
  name: string;
  description: string;
  sha256: string;
  bytes: number;
  enabled: boolean;
  revision: number;
  updated_by: string;
  updated_at: string;
};

type SkillDetail = SkillMeta & { body: string };

type SkillListResponse = {
  scope: string;
  channel?: string;
  skills: SkillMeta[];
};

const MAX_BODY_BYTES = 32 * 1024;
const MAX_DESCRIPTION_CHARS = 256;

/** Parse optional YAML frontmatter (`name`, `description`) from an imported SKILL.md. */
function parseSkillMarkdown(raw: string): {
  name?: string;
  description?: string;
  body: string;
} {
  const normalized = raw.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  if (!normalized.startsWith("---\n")) return { body: normalized };
  const end = normalized.indexOf("\n---\n", 4);
  if (end === -1) return { body: normalized };
  const front = normalized.slice(4, end);
  const body = normalized.slice(end + 5).trimStart();
  let name: string | undefined;
  let description: string | undefined;
  for (const line of front.split("\n")) {
    const colon = line.indexOf(":");
    if (colon === -1) continue;
    const key = line.slice(0, colon).trim().toLowerCase();
    const value = line
      .slice(colon + 1)
      .trim()
      .replace(/^["']|["']$/g, "");
    if (key === "name" && value) name = value.toLowerCase();
    if (key === "description" && value) description = value;
  }
  return { name, description, body: body || normalized };
}

function errorText(error: unknown, fallback: string): string {
  if (error instanceof ApiError) return error.message;
  if (error instanceof Error && error.message) return error.message;
  return fallback;
}

export function CustomSkills({
  csrf,
  scope,
  channel,
}: {
  csrf: string;
  scope: "workspace" | "channel";
  channel?: string;
}) {
  const listPath =
    scope === "channel" && channel
      ? "channels/" + encodeURIComponent(channel) + "/skills"
      : "skills";
  const [skills, setSkills] = useState<SkillMeta[] | undefined>();
  const [available, setAvailable] = useState(true);
  const [editing, setEditing] = useState<{ id?: string; revision?: number } | null>(null);
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [body, setBody] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();

  const [reload, setReload] = useState(0);
  const refresh = useCallback(() => setReload((n) => n + 1), []);

  useEffect(() => {
    const controller = new AbortController();
    client(
      controller.signal,
      csrf,
    )<SkillListResponse>(listPath)
      .then((data) => {
        if (!controller.signal.aborted) {
          setSkills(data.skills);
          setAvailable(true);
        }
      })
      .catch(() => {
        // Hide quietly if the server or mock does not expose custom skills.
        if (!controller.signal.aborted) setAvailable(false);
      });
    return () => controller.abort();
  }, [csrf, listPath, reload]);

  if (!available) return null;

  function startNew() {
    setEditing({});
    setName("");
    setDescription("");
    setBody("");
    setEnabled(true);
    setError(undefined);
    setNotice(undefined);
  }

  async function startEdit(skill: SkillMeta) {
    if (busy) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      const detail = await client(
        new AbortController().signal,
        csrf,
      )<SkillDetail>("skills/" + encodeURIComponent(skill.id));
      setEditing({ id: detail.id, revision: detail.revision });
      setName(detail.name);
      setDescription(detail.description);
      setBody(detail.body);
      setEnabled(detail.enabled);
    } catch (e) {
      setError(errorText(e, "Could not load skill."));
    } finally {
      setBusy(false);
    }
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (busy || !editing) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      if (editing.id) {
        await client(new AbortController().signal, csrf)<SkillDetail>(
          "skills/" + encodeURIComponent(editing.id),
          { revision: editing.revision, name, description, body, enabled },
          undefined,
          "PUT",
        );
        setNotice("Skill saved.");
      } else {
        await client(new AbortController().signal, csrf)<SkillDetail>(listPath, {
          name,
          description,
          body,
          enabled,
        });
        setNotice("Skill created.");
      }
      setEditing(null);
      refresh();
    } catch (e) {
      setError(errorText(e, "Could not save skill."));
    } finally {
      setBusy(false);
    }
  }

  async function toggleEnabled(skill: SkillMeta) {
    if (busy) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      await client(new AbortController().signal, csrf)<SkillDetail>(
        "skills/" + encodeURIComponent(skill.id),
        { revision: skill.revision, enabled: !skill.enabled },
        undefined,
        "PUT",
      );
      setNotice(skill.enabled ? "Skill disabled." : "Skill enabled.");
      refresh();
    } catch (e) {
      setError(errorText(e, "Could not update skill."));
    } finally {
      setBusy(false);
    }
  }

  async function remove(skill: SkillMeta) {
    if (busy) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      await client(new AbortController().signal, csrf)(
        "skills/" + encodeURIComponent(skill.id),
        null,
        undefined,
        "DELETE",
      );
      if (editing?.id === skill.id) setEditing(null);
      setNotice("Skill deleted.");
      refresh();
    } catch (e) {
      setError(errorText(e, "Could not delete skill."));
    } finally {
      setBusy(false);
    }
  }

  function handleImport(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    if (!file) return;
    void file.text().then((text) => {
      const parsed = parseSkillMarkdown(text);
      if (parsed.name && !name) setName(parsed.name);
      if (parsed.description && !description) setDescription(parsed.description);
      setBody(parsed.body);
    });
    event.target.value = "";
  }

  const bodyBytes = new TextEncoder().encode(body).length;
  const heading = scope === "workspace" ? "Custom skills" : "Channel custom skills";
  const subtitle =
    scope === "workspace"
      ? "Reusable Markdown guides Hoot and the background Implementer can load on demand in any channel. Channel skills with the same name override workspace skills."
      : "Reusable Markdown guides scoped to this channel. Skills here augment or override workspace skills with the same name.";

  return (
    <section className="panel pad stack" aria-label={heading}>
      <div className="between">
        <div className="tight">
          <h2>{heading}</h2>
          <p className="muted">{subtitle}</p>
        </div>
        {!editing && (
          <button type="button" className="button primary" disabled={busy} onClick={startNew}>
            Add skill
          </button>
        )}
      </div>
      {error && <p role="alert">{error}</p>}
      {notice && <p role="status">{notice}</p>}
      {editing && (
        <form className="stack" onSubmit={(e) => void save(e)}>
          <label className="tight">
            Import SKILL.md (optional)
            <input
              type="file"
              accept=".md,.markdown,text/markdown,text/plain"
              onChange={handleImport}
            />
          </label>
          <label className="tight">
            Name
            <input
              type="text"
              required
              placeholder="e.g. release-checklist"
              value={name}
              onChange={(event) => setName(event.target.value)}
            />
          </label>
          <label className="tight">
            Short description
            <input
              type="text"
              required
              maxLength={MAX_DESCRIPTION_CHARS}
              placeholder="One-line summary shown in the skill index"
              value={description}
              onChange={(event) => setDescription(event.target.value)}
            />
          </label>
          <label className="tight">
            Instructions (Markdown)
            <textarea
              rows={8}
              required
              value={body}
              onChange={(event) => setBody(event.target.value)}
            />
          </label>
          <small>
            {bodyBytes.toLocaleString()} / {MAX_BODY_BYTES.toLocaleString()} bytes
          </small>
          <label className="row">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(event) => setEnabled(event.target.checked)}
            />
            Enabled
          </label>
          <div className="actions">
            <button
              type="submit"
              className="button primary"
              disabled={busy || bodyBytes > MAX_BODY_BYTES}
            >
              {editing.id ? "Save skill" : "Create skill"}
            </button>
            <button
              type="button"
              className="button"
              disabled={busy}
              onClick={() => setEditing(null)}
            >
              Cancel
            </button>
          </div>
        </form>
      )}
      {skills && skills.length === 0 && !editing && (
        <p className="muted">No custom skills configured yet.</p>
      )}
      {skills && skills.length > 0 && (
        <ul className="stack">
          {skills.map((skill) => (
            <li key={skill.id} className="between">
              <div className="tight">
                <div className="row">
                  <code>{skill.name}</code>
                  <StatusPill tone={skill.enabled ? "good" : "warn"}>
                    {skill.enabled ? "Enabled" : "Disabled"}
                  </StatusPill>
                </div>
                <p className="muted">{skill.description}</p>
              </div>
              <div className="actions">
                <button
                  type="button"
                  className="button"
                  disabled={busy}
                  onClick={() => void startEdit(skill)}
                >
                  Edit
                </button>
                <button
                  type="button"
                  className="button"
                  disabled={busy}
                  onClick={() => void toggleEnabled(skill)}
                >
                  {skill.enabled ? "Disable" : "Enable"}
                </button>
                <button
                  type="button"
                  className="button"
                  disabled={busy}
                  onClick={() => void remove(skill)}
                >
                  Delete
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
