import { useEffect, useRef, useState } from "react";
import { Notice, useDashboard } from "./shared";

type CatalogTool = {
  name: string;
  description: string;
  input_schema: unknown;
  output_schema?: unknown;
  untrusted_annotations?: unknown;
};
type Catalog = { tools: CatalogTool[]; fingerprint: string };

export function McpToolCatalog({ plugin, revision }: { plugin: string; revision: string }) {
  const { request } = useDashboard();
  const active = useRef<AbortController | null>(null);
  const [catalog, setCatalog] = useState<Catalog>();
  const [selected, setSelected] = useState("");
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  useEffect(() => () => active.current?.abort(), []);

  async function inspect() {
    active.current?.abort();
    const current = new AbortController();
    active.current = current;
    setCatalog(undefined);
    setSelected("");
    setError(undefined);
    setBusy(true);
    try {
      const result = await request<Catalog>(
        "apps/setup/" + encodeURIComponent(plugin) + "/mcp-tools/preview",
        { schema_revision: revision },
        current.signal,
      );
      if (!current.signal.aborted) {
        setCatalog(result);
        setSelected(result.tools[0]?.name ?? "");
      }
    } catch (error) {
      if (!current.signal.aborted) setError(error);
    } finally {
      if (!current.signal.aborted) setBusy(false);
    }
  }

  const tool = catalog?.tools.find((item) => item.name === selected);
  return (
    <section className="panel pad stack mcp-tool-catalog" aria-label="MCP tool catalog">
      <div className="row">
        <h2>MCP tool catalog</h2>
        <span className="badge">Review only</span>
      </div>
      <p className="muted">
        See the tools this connection advertises. Previewing does not enable any tools in Hoot.
      </p>
      <div className="row">
        <button className="button" disabled={busy} onClick={() => void inspect()}>
          {busy ? "Discovering tools…" : catalog ? "Refresh tool catalog" : "Discover tools"}
        </button>
        {catalog && (
          <span role="status">
            {catalog.tools.length} {catalog.tools.length === 1 ? "tool" : "tools"} discovered
          </span>
        )}
      </div>
      {error != null && <Notice error={error} />}
      {tool && (
        <div className="stack">
          <label className="stack">
            Inspect a tool
            <select value={selected} onChange={(event) => setSelected(event.currentTarget.value)}>
              {catalog?.tools.map(({ name }) => (
                <option key={name} value={name}>
                  {name}
                </option>
              ))}
            </select>
          </label>
          <div className="stack">
            <h3>{tool.name}</h3>
            {tool.description && <p className="muted">{tool.description}</p>}
            <div>
              <strong>Input schema</strong>
              <pre className="panel pad" tabIndex={0} aria-label="Tool input schema">
                {JSON.stringify(tool.input_schema, null, 2)}
              </pre>
            </div>
            {tool.output_schema != null && (
              <div>
                <strong>Output schema</strong>
                <pre className="panel pad" tabIndex={0} aria-label="Tool output schema">
                  {JSON.stringify(tool.output_schema, null, 2)}
                </pre>
              </div>
            )}
            {tool.untrusted_annotations != null && (
              <div>
                <strong>Server annotations (unverified)</strong>
                <pre className="panel pad" tabIndex={0} aria-label="Server annotations">
                  {JSON.stringify(tool.untrusted_annotations, null, 2)}
                </pre>
              </div>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
