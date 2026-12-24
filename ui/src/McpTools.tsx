import { useEffect, useId, useState, type ReactNode } from "react";
import { ApiError } from "./api";
import { SearchField } from "./controls";
import { nativeId } from "./McpOAuthApps";
import { useDashboard } from "./shared";

const hints = ["read_only", "not_read_only", "destructive", "none"] as const;
const accesses = ["read", "write", "always", "off"] as const;
type Hint = (typeof hints)[number];
type Access = (typeof accesses)[number];
type Tool = {
  name: string;
  description: string;
  hint: Hint;
  /** False when Hoot cannot check the tool's input, so it is never offered. */
  usable: boolean;
  review?: string | null;
  access: Access;
  /** An admin's choice. Null follows the server. */
  setting: Access | null;
};
export type ToolList = { id: string; tools: Tool[]; policy: unknown };

function oneOf<T extends string>(values: readonly T[], value: unknown): value is T {
  return values.includes(value as T);
}

/** The saved tools of a connection, or null while Hoot has none. */
export function toolList(input: unknown, revision: number): ToolList | null {
  if (input === null) return null;
  const value = input as Partial<{
    id: string;
    revision: number;
    tools: unknown[];
    policy: unknown;
  }>;
  if (
    !value ||
    typeof value !== "object" ||
    typeof value.id !== "string" ||
    !nativeId.test(value.id) ||
    value.revision !== revision ||
    !Array.isArray(value.tools) ||
    value.tools.length > 512
  )
    throw new Error("Invalid MCP tool list");
  const tools = value.tools.map((row) => {
    const tool = row as Partial<Tool>;
    if (
      !tool ||
      typeof tool.name !== "string" ||
      typeof tool.description !== "string" ||
      !oneOf(hints, tool.hint) ||
      typeof tool.usable !== "boolean" ||
      (tool.review != null &&
        (typeof tool.review !== "string" || !/^[0-9a-f]{64}$/.test(tool.review))) ||
      !oneOf(accesses, tool.access) ||
      !(tool.setting === null || oneOf(accesses, tool.setting))
    )
      throw new Error("Invalid MCP tool list");
    return tool as Tool;
  });
  return { id: value.id, tools, policy: value.policy };
}

export function counts(list: ToolList) {
  const offered = (tool: Tool) => tool.usable && tool.access !== "off";
  const reads = list.tools.filter((tool) => offered(tool) && tool.access === "read").length;
  const off = list.tools.filter((tool) => !offered(tool)).length;
  return { reads, writes: list.tools.length - reads - off, off };
}

function automatic(hint: Hint): string {
  if (hint === "read_only") return "Automatic (read)";
  if (hint === "destructive") return "Automatic (write, asks)";
  return "Automatic (write)";
}

function policyText(policy: unknown): string {
  const tools = (policy as { tools?: object } | null)?.tools;
  return tools && Object.keys(tools).length ? JSON.stringify(policy, null, 2) : "";
}

/** `version` changes when the connection's tools were listed again. */
export function McpTools({
  path,
  revision,
  version,
  refreshing,
  onList,
  children,
}: {
  path: string;
  revision: number;
  version: unknown;
  refreshing: boolean;
  onList: (id: string | undefined) => void;
  /** Shown with the advanced settings. */
  children?: ReactNode;
}) {
  const { request, write, busy, session } = useDashboard();
  const admin = session.role === "owner" || session.role === "admin";
  const [list, setList] = useState<ToolList | null>();
  const [failed, setFailed] = useState(false);
  const [reload, setReload] = useState(0);
  const [notice, setNotice] = useState("");
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState(12);
  useEffect(() => {
    const controller = new AbortController();
    request<{ list: unknown }>(path, undefined, controller.signal)
      .then((value) => {
        if (controller.signal.aborted) return;
        setList(toolList(value.list, revision));
        setFailed(false);
      })
      .catch(() => {
        if (!controller.signal.aborted) setFailed(true);
      });
    return () => controller.abort();
  }, [path, revision, request, reload, version]);

  const listId = list?.id;
  useEffect(() => onList(listId), [listId, onList]);

  function save(change: object, done: string) {
    if (!list) return;
    setNotice("");
    void write(async () => {
      const value = await request<{ list: unknown }>(path, { id: list.id, ...change });
      setList(toolList(value.list, revision));
      setNotice(done);
    }).catch((error: unknown) => {
      if (error instanceof ApiError && error.status === 400) {
        setNotice(error.message);
        return;
      }
      setNotice("That change wasn’t saved. The current tools are shown again.");
      setReload((n) => n + 1);
    });
  }

  const needle = query.trim().toLowerCase();
  const matches = (list?.tools ?? []).filter((tool) => tool.name.toLowerCase().includes(needle));
  const total = list && counts(list);
  return (
    <section className="panel pad stack" aria-label="Tools">
      <div className="between">
        <h2>Tools</h2>
        {total && (
          <span className="muted">
            {total.reads} read · {total.writes} write{total.off > 0 && ` · ${total.off} off`}
          </span>
        )}
      </div>
      <p className="muted">
        Automatic tools follow the server’s read and write marks. Tools that need review start off.
        Writes follow each channel’s write setting.
      </p>
      {notice && <p role="status">{notice}</p>}
      {failed && (
        <div className="between actions">
          <p role="alert">Hoot could not load the tools.</p>
          <button className="button" disabled={busy} onClick={() => setReload((n) => n + 1)}>
            Try again
          </button>
        </div>
      )}
      {!failed && list === undefined && <p role="status">Loading tools…</p>}
      {!failed && list === null && !refreshing && <p>Hoot has no tools from this server yet.</p>}
      {list && (
        <>
          {list.tools.length > 12 && (
            <SearchField
              label="Search tools"
              placeholder="Find a tool"
              value={query}
              onChange={(value) => {
                setQuery(value);
                setLimit(12);
              }}
            />
          )}
          <div className="mcp-rows">
            {matches.slice(0, limit).map((tool) => (
              <div className="mcp-row" key={tool.name}>
                <span>
                  <strong>{tool.name}</strong>
                  {tool.description && (
                    <small className="muted" title={tool.description}>
                      {tool.description}
                    </small>
                  )}
                </span>
                {tool.usable ? (
                  <select
                    aria-label={"Use of " + tool.name}
                    value={tool.review ? tool.access : (tool.setting ?? "automatic")}
                    disabled={busy || !admin}
                    onChange={(event) => {
                      const setting = event.target.value;
                      save(
                        {
                          tool: {
                            name: tool.name,
                            setting: setting === "automatic" ? null : setting,
                            ...(tool.review ? { review: tool.review } : {}),
                          },
                        },
                        `${tool.name} saved.`,
                      );
                    }}
                  >
                    {tool.review ? (
                      <>
                        <option value="off">Off · Needs admin review</option>
                        {tool.hint === "read_only" ? (
                          <option value="read">Enable read</option>
                        ) : (
                          <option value="write">Enable write</option>
                        )}
                      </>
                    ) : (
                      <>
                        <option value="automatic">{automatic(tool.hint)}</option>
                        <option value="read">Read</option>
                        <option value="write">Write</option>
                        <option value="always">Write, never asks</option>
                        <option value="off">Off</option>
                      </>
                    )}
                  </select>
                ) : (
                  <small className="muted">
                    Unavailable · Hoot can’t validate this tool’s inputs
                  </small>
                )}
              </div>
            ))}
            {!matches.length && <p>No matching tools.</p>}
            {matches.length > limit && (
              <button
                className="button mcp-back"
                type="button"
                onClick={() => setLimit(limit + 12)}
              >
                Show more tools
              </button>
            )}
          </div>
          <details>
            <summary>Advanced</summary>
            {children}
            <Policy
              key={policyText(list.policy)}
              saved={policyText(list.policy)}
              onSave={(policy) => save({ policy }, "Connection policy saved.")}
            />
          </details>
        </>
      )}
    </section>
  );
}

function Policy({ saved, onSave }: { saved: string; onSave: (policy: object) => void }) {
  const { busy } = useDashboard();
  const [text, setText] = useState(saved);
  const [error, setError] = useState("");
  const id = useId();
  return (
    <form
      className="stack"
      onSubmit={(event) => {
        event.preventDefault();
        // The server validates the rules; the client only checks the JSON.
        try {
          const policy: unknown = text.trim() ? JSON.parse(text) : { tools: {} };
          if (!policy || typeof policy !== "object" || Array.isArray(policy)) throw new Error();
          onSave(policy);
        } catch {
          setError("Enter the connection policy as a JSON object, or leave it empty.");
        }
      }}
    >
      <label htmlFor={id}>Connection policy (JSON)</label>
      <small id={id + "-help"}>
        Limit arguments and shape results. Keys are "*" or the name of a tool.
      </small>
      <textarea
        id={id}
        aria-invalid={error ? true : undefined}
        aria-describedby={id + "-help" + (error ? " " + id + "-error" : "")}
        value={text}
        placeholder='{"tools": {"*": {"result": {"reject_binary": true}}}}'
        rows={6}
        spellCheck={false}
        disabled={busy}
        onChange={(event) => {
          setText(event.currentTarget.value);
          setError("");
        }}
      />
      {error && (
        <small className="field-error" id={id + "-error"} role="alert">
          {error}
        </small>
      )}
      <button className="button mcp-back" disabled={busy || text === saved}>
        Save connection policy
      </button>
    </form>
  );
}
