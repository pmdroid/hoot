import { useEffect, useRef, useState } from "react";
import { ApiError } from "./api";
import { Notice, useDashboard } from "./shared";

type CatalogTool = {
  name: string;
  description: string;
  input_schema: unknown;
  output_schema?: unknown;
  untrusted_annotations?: unknown;
};
// One row of the reviewed read list: the server's unverified hint and whether
// a call runs as a read without a confirmation.
type ReadRow = {
  name: string;
  hint: "read_only" | "not_read_only" | "destructive" | "none";
  read: boolean;
  source?: "server" | "approval" | "operator";
};
type Catalog = { tools: CatalogTool[]; fingerprint: string; read_list?: ReadRow[] };
type Approval = {
  id: string;
  fingerprint: string;
  tool_count: number;
  read_count: number;
  read_list?: ReadRow[];
};

const HINTS = {
  read_only: "read-only",
  not_read_only: "changes data",
  destructive: "destructive",
  none: "none",
};

function refuted(row?: ReadRow) {
  return row?.hint === "not_read_only" || row?.hint === "destructive";
}

function readStatus(row: ReadRow | undefined, marked: boolean) {
  if (refuted(row)) return "Write, because the server says it can change data";
  if (row?.source === "operator") return "Read, runs without asking (operator read list)";
  return marked || row?.read ? "Read, runs without asking" : "Write, follows the channel";
}

function toggle(names: string[], name: string, checked: boolean) {
  return checked ? [...new Set([...names, name])] : names.filter((item) => item !== name);
}

export function McpToolCatalog({ plugin, revision }: { plugin: string; revision: string }) {
  const { request } = useDashboard();
  const active = useRef<AbortController | null>(null);
  const [catalog, setCatalog] = useState<Catalog>();
  const [selected, setSelected] = useState("");
  const [approval, setApproval] = useState<Approval | null>();
  const [reads, setReads] = useState<string[]>([]);
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  const base = "apps/setup/" + encodeURIComponent(plugin) + "/mcp-tools/";
  useEffect(() => {
    const controller = new AbortController();
    request<{ approval: Approval | null }>(base + "approval", undefined, controller.signal)
      .then((result) => {
        if (!controller.signal.aborted) setApproval(result.approval);
      })
      .catch((error) => {
        if (!controller.signal.aborted) setError(error);
      });
    return () => {
      controller.abort();
      active.current?.abort();
    };
  }, [base, request]);

  async function inspect() {
    active.current?.abort();
    const current = new AbortController();
    active.current = current;
    setCatalog(undefined);
    setSelected("");
    setReads([]);
    setError(undefined);
    setBusy(true);
    try {
      const result = await request<Catalog>(
        base + "preview",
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

  async function update(action: "approve" | "revoke") {
    if (busy || (action === "approve" ? !catalog || !reads.length || approval !== null : !approval))
      return;
    active.current?.abort();
    const current = new AbortController();
    active.current = current;
    setError(undefined);
    setBusy(true);
    try {
      const result = await request<{ approval: Approval | null }>(
        base + (action === "approve" ? "approval" : "revoke"),
        action === "approve"
          ? {
              schema_revision: revision,
              fingerprint: catalog?.fingerprint,
              selection: { mode: "all" },
              read_only: reads,
            }
          : { id: approval?.id },
        current.signal,
      );
      if (!current.signal.aborted) {
        setApproval(result.approval);
        setCatalog(undefined);
        setReads([]);
      }
    } catch (error) {
      if (!current.signal.aborted) {
        if (error instanceof ApiError && error.status === 409) {
          setCatalog(undefined);
          setReads([]);
        }
        setError(error);
      }
    } finally {
      if (!current.signal.aborted) setBusy(false);
    }
  }

  const tool = catalog?.tools.find((item) => item.name === selected);
  const row = (approval?.read_list ?? catalog?.read_list)?.find((item) => item.name === selected);
  return (
    <section className="panel pad stack mcp-tool-catalog" aria-label="MCP tool catalog">
      <div className="row">
        <h2>MCP tools</h2>
      </div>
      <p className="muted">
        Tools the server marks as read-only run without a question. Every other tool counts as a
        write and follows the channel’s write setting. If the server left out a mark, you can mark
        the tool as a read here.
      </p>
      <div className="row">
        <button className="button" disabled={busy} onClick={() => void inspect()}>
          {busy ? "Discovering tools…" : catalog ? "Refresh tools" : "Discover tools"}
        </button>
        {catalog && (
          <span role="status">
            {catalog.tools.length} {catalog.tools.length === 1 ? "tool" : "tools"} discovered
          </span>
        )}
      </div>
      {error != null && <Notice error={error} />}
      {approval && (
        <div className="between panel pad" aria-label="Your read marks" role="region">
          <div className="tight">
            <strong>Your read marks</strong>
            <small>
              {approval.read_count} of {approval.tool_count} tools marked as reads
            </small>
            {approval.read_list && approval.read_list.length > 0 && (
              <details>
                <summary>All tools</summary>
                <ul aria-label="All tools">
                  {approval.read_list.map((item) => (
                    <li key={item.name}>
                      <code>{item.name}</code>: {readStatus(item, false)}. Server mark:{" "}
                      {HINTS[item.hint]}.
                    </li>
                  ))}
                </ul>
              </details>
            )}
          </div>
          <button
            className="button"
            type="button"
            disabled={busy}
            onClick={() => void update("revoke")}
          >
            Remove read marks
          </button>
        </div>
      )}
      {catalog && !catalog.tools.length && <p>No tools were listed.</p>}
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
            {approval === null && row?.hint !== "read_only" && (
              <label className="row">
                <input
                  type="checkbox"
                  checked={reads.includes(tool.name)}
                  disabled={busy || refuted(row)}
                  onChange={(event) =>
                    setReads(toggle(reads, tool.name, event.currentTarget.checked))
                  }
                />
                Mark {tool.name} as a read
              </label>
            )}
            <small role="note" aria-label="Read status">
              {readStatus(row, approval === null && reads.includes(tool.name))}.
              {row && ` Server mark: ${HINTS[row.hint]}.`}
            </small>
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
      {approval === null && reads.length > 0 && (
        <div>
          <button
            className="button"
            type="button"
            disabled={busy}
            onClick={() => void update("approve")}
          >
            Save read marks ({reads.length})
          </button>
        </div>
      )}
    </section>
  );
}
