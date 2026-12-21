import { useEffect, useRef, useState } from "react";
import { Notice, useDashboard } from "./shared";

type Skill = { uri: string; name: string; description: string; reviewable: boolean };
type Approval = { id: string; name: string; uri: string; sha256: string; read_tool: string };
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
  const [receipt, setReceipt] = useState<string>();
  const [permittedTools, setPermittedTools] = useState<{ name: string }[]>([]);
  const [readTool, setReadTool] = useState("");
  const [approved, setApproved] = useState<Approval[]>([]);
  const [message, setMessage] = useState("");
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  const path = "apps/setup/" + encodeURIComponent(plugin) + "/mcp-skills/";
  useEffect(() => {
    const controller = new AbortController();
    request<{ approved: Approval[] }>(path + "approved", undefined, controller.signal)
      .then((result) => {
        if (!controller.signal.aborted) setApproved(result.approved);
      })
      .catch((error) => {
        if (!controller.signal.aborted) setError(error);
      });
    return () => {
      controller.abort();
      active.current?.abort();
    };
  }, [request, path]);

  const inspect = async (uri?: string) => {
    active.current?.abort();
    const current = new AbortController();
    active.current = current;
    setError(undefined);
    setPreview(undefined);
    setReceipt(undefined);
    setReadTool("");
    setMessage("");
    setBusy(true);
    try {
      if (uri) {
        const result = await request<{
          preview: Preview;
          receipt: string;
          read_tools: { name: string }[];
        }>(path + "preview", { schema_revision: revision, uri }, current.signal);
        if (!current.signal.aborted) {
          setPreview(result.preview);
          setReceipt(result.receipt);
          setPermittedTools(result.read_tools);
        }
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

  const update = async (action: "approve" | "revoke", id?: string) => {
    if (busy || (action === "approve" && (!preview || !receipt || !readTool))) return;
    active.current?.abort();
    const current = new AbortController();
    active.current = current;
    setError(undefined);
    setBusy(true);
    setMessage("");
    try {
      const result = await request<{ approved: Approval[] }>(
        path + action,
        action === "approve" ? { receipt, sha256: preview?.sha256, read_tool: readTool } : { id },
        current.signal,
      );
      if (!current.signal.aborted) {
        setApproved(result.approved);
        setPreview(undefined);
        setReceipt(undefined);
        setReadTool("");
        setMessage(
          action === "approve" ? "Snapshot approved for read-only use." : "Snapshot revoked.",
        );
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
        Inspect skills from this app’s saved MCP server. You can approve an exact text snapshot for
        read-only work. This never runs files or grants new tools.
      </p>
      {busy && <p role="status">Reading MCP skills…</p>}
      {message && <p role="status">{message}</p>}
      {approved.length > 0 && (
        <div className="stack" aria-label="Approved snapshots" role="region">
          <h3>Approved snapshots</h3>
          {approved.map((snapshot) => (
            <div className="between" key={snapshot.id}>
              <div className="tight">
                <strong>{snapshot.name}</strong>
                <small>
                  {snapshot.uri} · requires {snapshot.read_tool}
                </small>
                <small style={{ overflowWrap: "anywhere" }}>SHA-256 · {snapshot.sha256}</small>
              </div>
              <button
                className="button"
                type="button"
                disabled={busy}
                onClick={() => void update("revoke", snapshot.id)}
              >
                Revoke snapshot
              </button>
            </div>
          ))}
        </div>
      )}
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
          <p>Verified against the server’s SHA-256 digest. Not approved. No tools are granted.</p>
          <small style={{ overflowWrap: "anywhere" }}>SHA-256 · {preview.sha256}</small>
          <pre className="panel pad" style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
            {preview.instructions}
          </pre>
          {receipt && permittedTools.length > 0 && (
            <div className="stack">
              <label className="label" htmlFor="mcp-skill-required-read">
                Existing read tool required
              </label>
              <select
                id="mcp-skill-required-read"
                value={readTool}
                disabled={busy}
                onChange={(event) => setReadTool(event.target.value)}
              >
                <option value="">Choose a reviewed read tool</option>
                {permittedTools.map(({ name }) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
              <small>
                Approve only after comparing the text above. Hoot still requires the channel’s live
                grant; this does not add one.
              </small>
              <div>
                <button
                  className="button primary"
                  type="button"
                  disabled={!readTool || busy}
                  onClick={() => void update("approve")}
                >
                  Approve this snapshot
                </button>
              </div>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
