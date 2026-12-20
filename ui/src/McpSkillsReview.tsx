import { useEffect, useRef, useState } from "react";
import { Notice, useDashboard } from "./shared";

type Skill = { uri: string; name: string; description: string; reviewable: boolean };
type Preview = {
  uri: string;
  name: string;
  instructions: string;
  sha256: string;
};

export function McpSkillsReview({ plugin, revision }: { plugin: string; revision: string }) {
  const { request } = useDashboard();
  const active = useRef<AbortController | null>(null);
  const [skills, setSkills] = useState<Skill[]>();
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  useEffect(() => () => active.current?.abort(), []);

  const inspect = async (uri?: string) => {
    active.current?.abort();
    const current = new AbortController();
    active.current = current;
    setError(undefined);
    setPreview(undefined);
    setBusy(true);
    const path = "apps/setup/" + encodeURIComponent(plugin) + "/mcp-skills/";
    try {
      if (uri) {
        const result = await request<{ preview: Preview }>(
          path + "preview",
          { schema_revision: revision, uri },
          current.signal,
        );
        if (!current.signal.aborted) setPreview(result.preview);
      } else {
        setSkills(undefined);
        const result = await request<{ skills: Skill[] }>(
          path + "list",
          { schema_revision: revision },
          current.signal,
        );
        if (!current.signal.aborted) setSkills(result.skills);
      }
    } catch (error) {
      if (!current.signal.aborted) setError(error);
    } finally {
      if (!current.signal.aborted) setBusy(false);
    }
  };

  return (
    <section className="panel pad stack" aria-label="MCP skills">
      <div className="between">
        <h2>MCP skills</h2>
        <button className="button" type="button" disabled={busy} onClick={() => void inspect()}>
          Discover skills
        </button>
      </div>
      <p>
        Inspect skills from this app’s saved MCP server. This preview does not install a skill, run
        files, or grant access to tools.
      </p>
      {busy && <p role="status">Reading MCP skills…</p>}
      {error != null && <Notice error={error} />}
      {skills?.length === 0 && <p>No skills were listed.</p>}
      {skills?.map((skill) => (
        <div className="between" key={skill.uri}>
          <div className="tight">
            <strong>{skill.name}</strong>
            <small>{skill.description}</small>
            <small style={{ overflowWrap: "anywhere" }}>{skill.uri}</small>
          </div>
          <button
            className="button"
            type="button"
            disabled={busy || !skill.reviewable}
            onClick={() => void inspect(skill.uri)}
          >
            {skill.reviewable ? "Preview skill" : "Unsupported format"}
          </button>
        </div>
      ))}
      {preview && (
        <div className="stack" aria-label="Verified skill preview" role="region">
          <div className="between">
            <h3>{preview.name}</h3>
            <button type="button" className="button" onClick={() => setPreview(undefined)}>
              Close preview
            </button>
          </div>
          <p>Verified against the server’s SHA-256 digest. Not installed. No tools are granted.</p>
          <small style={{ overflowWrap: "anywhere" }}>SHA-256 · {preview.sha256}</small>
          <pre className="panel pad" style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
            {preview.instructions}
          </pre>
        </div>
      )}
    </section>
  );
}
