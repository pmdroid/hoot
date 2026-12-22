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
  source?: "approval" | "operator";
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
  if (refuted(row)) return "Asks first, because the server reports it can change data";
  if (row?.source === "operator") return "Runs without asking (operator read list)";
  return marked || row?.read ? "Runs without asking" : "Asks first";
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
  const [mode, setMode] = useState<"subset" | "all">("subset");
  const [chosen, setChosen] = useState<string[]>([]);
  const [reads, setReads] = useState<string[]>([]);
  const [confirmed, setConfirmed] = useState(false);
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

  function clearSelection() {
    setChosen([]);
    setReads([]);
    setConfirmed(false);
  }

  async function inspect() {
    active.current?.abort();
    const current = new AbortController();
    active.current = current;
    setCatalog(undefined);
    setSelected("");
    setMode("subset");
    clearSelection();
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

  const count = mode === "all" ? (catalog?.tools.length ?? 0) : chosen.length;

  async function update(action: "approve" | "revoke") {
    if (
      busy ||
      (action === "approve" ? !catalog || !confirmed || !count || approval !== null : !approval)
    )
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
              selection: mode === "all" ? { mode: "all" } : { mode: "subset", names: chosen },
              read_only: reads,
            }
          : { id: approval?.id },
        current.signal,
      );
      if (!current.signal.aborted) {
        setApproval(result.approval);
        setCatalog(undefined);
        clearSelection();
      }
    } catch (error) {
      if (!current.signal.aborted) {
        if (error instanceof ApiError && error.status === 409) {
          setCatalog(undefined);
          clearSelection();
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
        <h2>MCP tool catalog</h2>
        <span className="badge">Read review</span>
      </div>
      <p className="muted">
        Review what this connection advertises. Approving a catalog does not grant channel access.
        Where a channel already allows this app, a tool you mark read-only runs without a
        confirmation. Every other tool asks first, whatever the server hints.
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
      {approval && (
        <div className="between panel pad" aria-label="Current catalog approval" role="region">
          <div className="tight">
            <strong>Catalog approved</strong>
            <small>
              {approval.tool_count} approved · {approval.read_count} marked read-only
            </small>
            {approval.read_list && approval.read_list.length > 0 && (
              <details>
                <summary>Reviewed read list</summary>
                <ul aria-label="Reviewed read list">
                  {approval.read_list.map((item) => (
                    <li key={item.name}>
                      <code>{item.name}</code>: {readStatus(item, false)}. Server hint:{" "}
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
            Revoke catalog approval
          </button>
        </div>
      )}
      {approval === null &&
        catalog &&
        (catalog.tools.length > 0 ? (
          <label className="stack">
            Tools to approve
            <select
              value={mode}
              disabled={busy}
              onChange={(event) => {
                setMode(event.currentTarget.value === "all" ? "all" : "subset");
                clearSelection();
              }}
            >
              <option value="subset">Choose individual tools</option>
              <option value="all">All tools in this catalog</option>
            </select>
          </label>
        ) : (
          <p>No tools were listed.</p>
        ))}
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
            {approval === null && (
              <div className="stack">
                {mode === "subset" && (
                  <label className="row">
                    <input
                      type="checkbox"
                      checked={chosen.includes(tool.name)}
                      disabled={busy}
                      onChange={(event) => {
                        const checked = event.currentTarget.checked;
                        setChosen(toggle(chosen, tool.name, checked));
                        if (!checked) setReads(toggle(reads, tool.name, false));
                        setConfirmed(false);
                      }}
                    />
                    Include {tool.name} in this approval
                  </label>
                )}
                <label className="row">
                  <input
                    type="checkbox"
                    checked={reads.includes(tool.name)}
                    disabled={
                      busy || refuted(row) || (mode === "subset" && !chosen.includes(tool.name))
                    }
                    onChange={(event) => {
                      setReads(toggle(reads, tool.name, event.currentTarget.checked));
                      setConfirmed(false);
                    }}
                  />
                  Mark {tool.name} read-only
                </label>
                <small className="muted">
                  Tools are treated as writes unless you explicitly verify a tool is read-only.
                </small>
              </div>
            )}
            <small role="note" aria-label="Read status">
              {readStatus(row, approval === null && reads.includes(tool.name))}.
              {row && ` Server hint (unverified): ${HINTS[row.hint]}.`}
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
      {approval === null && catalog && catalog.tools.length > 0 && (
        <div className="stack panel pad">
          <strong>
            {count} selected · {reads.length} marked read-only
          </strong>
          <label className="row">
            <input
              type="checkbox"
              checked={confirmed}
              disabled={busy || !count}
              onChange={(event) => setConfirmed(event.currentTarget.checked)}
            />
            I reviewed this exact tool selection.
          </label>
          <div>
            <button
              className="button"
              type="button"
              disabled={busy || !count || !confirmed}
              onClick={() => void update("approve")}
            >
              Approve tool catalog
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
