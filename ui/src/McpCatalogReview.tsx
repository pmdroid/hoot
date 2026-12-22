import { useEffect, useId, useState } from "react";
import { ApiError } from "./api";
import { SearchField, StatusPill } from "./controls";
import { nativeId } from "./McpOAuthApps";
import { useDashboard } from "./shared";

export type ReviewedPreview = { fingerprint: string; names: string[] };
const fingerprintPattern = /^[0-9a-f]{64}$/;

export function catalogFingerprint(value: unknown): string {
  if (typeof value !== "string" || !fingerprintPattern.test(value))
    throw new Error("Invalid MCP catalog fingerprint");
  return value;
}

type Receipt = {
  id: string;
  revision: number;
  fingerprint: string;
  tool_count: number;
  read_count: number;
};

function approvalReceipt(input: unknown, revision: number): Receipt | null {
  if (input === null) return null;
  if (!input || typeof input !== "object") throw new Error("Invalid MCP approval");
  const value = input as Partial<Receipt>;
  if (
    typeof value.id !== "string" ||
    !nativeId.test(value.id) ||
    value.revision !== revision ||
    typeof value.tool_count !== "number" ||
    !Number.isSafeInteger(value.tool_count) ||
    value.tool_count < 1 ||
    value.tool_count > 512 ||
    typeof value.read_count !== "number" ||
    !Number.isSafeInteger(value.read_count) ||
    value.read_count < 0 ||
    value.read_count > value.tool_count
  )
    throw new Error("Invalid MCP approval");
  return {
    id: value.id,
    revision,
    fingerprint: catalogFingerprint(value.fingerprint),
    tool_count: value.tool_count,
    read_count: value.read_count,
  };
}

type Load = { receipt: Receipt | null } | { error: "unavailable" | "failed" };

// The server validates the policy; the client only checks it is a JSON object.
function connectionPolicy(text: string): object | undefined {
  if (!text.trim()) return undefined;
  const value: unknown = JSON.parse(text);
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("Connection policy must be a JSON object");
  return value;
}

function policyEntries(value: unknown): number {
  const tools =
    value && typeof value === "object" ? (value as { tools?: unknown }).tools : undefined;
  return tools && typeof tools === "object" ? Object.keys(tools).length : 0;
}

export function McpCatalogReview({
  path,
  revision,
  preview,
  onDiscover,
  canDiscover,
  onInvalidatePreview,
}: {
  path: string;
  revision: number;
  preview?: ReviewedPreview;
  onDiscover: () => void;
  canDiscover: boolean;
  onInvalidatePreview: () => void;
}) {
  const { request, write, busy } = useDashboard();
  const [loaded, setLoaded] = useState<Load>();
  const [reload, setReload] = useState(0);
  const [notice, setNotice] = useState("");
  const [confirmRevoke, setConfirmRevoke] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    request<{ approval: unknown }>(path, undefined, controller.signal)
      .then((value) => {
        if (!controller.signal.aborted)
          setLoaded({ receipt: approvalReceipt(value.approval, revision) });
      })
      .catch((error) => {
        if (!controller.signal.aborted)
          setLoaded({
            error: error instanceof ApiError && error.status === 404 ? "unavailable" : "failed",
          });
      });
    return () => controller.abort();
  }, [path, revision, request, reload]);

  function refresh() {
    setLoaded(undefined);
    setConfirmRevoke(false);
    setReload((n) => n + 1);
  }

  function fail(error: unknown) {
    if (error instanceof ApiError && error.status === 409) {
      setNotice(
        "The connection or catalog changed. Refresh MCP status and discover the tools again before approving.",
      );
      onInvalidatePreview();
      refresh();
    } else {
      setNotice("Hoot could not confirm the request. Refresh approval status before trying again.");
      refresh();
    }
  }

  const receipt = loaded && "receipt" in loaded ? loaded.receipt : undefined;
  return (
    <section className="panel pad stack mcp-review" aria-label="Tools for this connection">
      <h3>Tools</h3>
      <p>Saving a tool selection does not share this connection with any channel.</p>
      {notice && <p role="status">{notice}</p>}
      {!loaded && <p role="status">Loading catalog approval…</p>}
      {loaded && "error" in loaded && (
        <div className="between actions">
          <p>
            {loaded.error === "unavailable"
              ? "Catalog approval isn’t available on this Hoot server."
              : "Hoot could not load the catalog approval."}
          </p>
          <button className="button" disabled={busy} onClick={refresh}>
            Refresh approval status
          </button>
        </div>
      )}
      {receipt && (
        <div className="stack">
          <div className="between actions">
            <strong>
              {receipt.tool_count} approved · {receipt.read_count} marked read-only
            </strong>
            <StatusPill tone="accent">Tool access saved</StatusPill>
          </div>
          {receipt.read_count === 0 && (
            <p>
              This connection can’t be shared with a channel yet. Revoke this approval, discover
              tools again, and mark the tools you’ve verified as read-only.
            </p>
          )}
          {preview && preview.fingerprint !== receipt.fingerprint && (
            <p>
              This approval is for a different catalog. Revoke it before approving the latest
              discovery.
            </p>
          )}
          {!confirmRevoke ? (
            <button
              className="button mcp-back"
              disabled={busy}
              onClick={() => setConfirmRevoke(true)}
            >
              Revoke catalog approval
            </button>
          ) : (
            <div className="actions">
              <p>This removes the saved approval for this connection.</p>
              <button className="button" disabled={busy} onClick={() => setConfirmRevoke(false)}>
                Keep approval
              </button>
              <button
                className="button"
                disabled={busy}
                onClick={() => {
                  setNotice("");
                  void write(async () => {
                    const value = await request<{ revoked: boolean }>(path + "/revoke", {
                      id: receipt.id,
                    });
                    if (value.revoked !== true) throw new Error("Revocation not confirmed");
                    setLoaded({ receipt: null });
                    setConfirmRevoke(false);
                    setNotice("Catalog approval revoked.");
                  }).catch(fail);
                }}
              >
                Confirm revoke
              </button>
            </div>
          )}
        </div>
      )}
      {receipt === null && !preview && (
        <div className="between actions">
          <p>Tool access hasn’t been configured yet.</p>
          {canDiscover && (
            <button className="button" disabled={busy} onClick={onDiscover}>
              Refresh tools
            </button>
          )}
        </div>
      )}
      {receipt === null && preview && (
        <Selection
          key={preview.fingerprint}
          preview={preview}
          onApprove={(selection, read_only, policy) => {
            setNotice("");
            void write(async () => {
              const response = await request<{ approval: unknown; policy?: unknown }>(path, {
                revision,
                fingerprint: preview.fingerprint,
                selection,
                read_only,
                ...(policy ? { policy } : {}),
              });
              const saved = approvalReceipt(response.approval, revision);
              const count =
                selection.mode === "all" ? preview.names.length : selection.names.length;
              if (
                !saved ||
                saved.fingerprint !== preview.fingerprint ||
                saved.tool_count !== count ||
                saved.read_count !== read_only.length
              )
                throw new Error("Unexpected catalog approval receipt");
              const entries = policyEntries(response.policy);
              if (policy && entries !== policyEntries(policy))
                throw new Error("Unexpected connection policy receipt");
              setLoaded({ receipt: saved });
              setNotice(
                entries
                  ? `Tool access and a connection policy for ${entries} ${entries === 1 ? "entry" : "entries"} saved. No channel access was granted.`
                  : "Tool access saved. No channel access was granted.",
              );
            }).catch((error: unknown) => {
              // Keep the reviewed form so the policy can be corrected.
              if (policy && error instanceof ApiError && error.status === 400)
                setNotice("Tool access wasn’t saved. " + error.message);
              else fail(error);
            });
          }}
        />
      )}
    </section>
  );
}

type CatalogSelection = { mode: "all" } | { mode: "subset"; names: string[] };

function Selection({
  preview,
  onApprove,
}: {
  preview: ReviewedPreview;
  onApprove: (selection: CatalogSelection, reads: string[], policy?: object) => void;
}) {
  const { busy } = useDashboard();
  const [included, setIncluded] = useState<string[]>(() => [...preview.names]);
  const [reads, setReads] = useState<string[]>([]);
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState(12);
  const [policyText, setPolicyText] = useState("");
  const [policyError, setPolicyError] = useState("");
  const policyId = useId();
  const count = included.length;
  const needle = query.trim().toLowerCase();
  const matches = preview.names.filter((name) => name.toLowerCase().includes(needle));
  const toggle = (values: string[], name: string, checked: boolean) =>
    checked
      ? [...values.filter((value) => value !== name), name]
      : values.filter((value) => value !== name);
  return (
    <form
      className="stack"
      onSubmit={(event) => {
        event.preventDefault();
        if (busy || !count) return;
        let policy: object | undefined;
        try {
          policy = connectionPolicy(policyText);
        } catch {
          setPolicyError("Enter the connection policy as a JSON object, or leave it empty.");
          return;
        }
        setPolicyError("");
        onApprove(
          count === preview.names.length ? { mode: "all" } : { mode: "subset", names: included },
          reads,
          policy,
        );
      }}
    >
      <fieldset className="stack" disabled={busy}>
        <p>
          {count} selected · {reads.length} marked read-only
        </p>
        <p>
          Mark a tool read-only only after verifying that it cannot make changes. Provider hints do
          not select anything for you.
        </p>
        <SearchField
          label="Search discovered tools"
          placeholder="Find a tool"
          value={query}
          onChange={(value) => {
            setQuery(value);
            setLimit(12);
          }}
        />
        <div className="stack mcp-review-tools">
          {matches.slice(0, limit).map((name) => {
            const chosen = included.includes(name);
            return (
              <div className="between actions divider" key={name}>
                <strong>{name}</strong>
                <div className="actions">
                  <label className="row">
                    <input
                      type="checkbox"
                      aria-label={"Include " + name}
                      checked={chosen}
                      onChange={(event) => {
                        const checked = event.target.checked;
                        setIncluded((current) => toggle(current, name, checked));
                        if (!checked)
                          setReads((current) => current.filter((item) => item !== name));
                      }}
                    />{" "}
                    Include
                  </label>
                  <label className="row">
                    <input
                      type="checkbox"
                      aria-label={"Mark " + name + " read-only"}
                      disabled={!chosen}
                      checked={reads.includes(name)}
                      onChange={(event) => {
                        const checked = event.target.checked;
                        setReads((current) => toggle(current, name, checked));
                      }}
                    />{" "}
                    Read-only
                  </label>
                </div>
              </div>
            );
          })}
          {!matches.length && <p>No matching tools.</p>}
          {matches.length > limit && (
            <button className="button mcp-back" type="button" onClick={() => setLimit(limit + 12)}>
              Show more tools
            </button>
          )}
        </div>
        <div className="stack">
          <label htmlFor={policyId}>Connection policy (JSON, optional)</label>
          <small id={policyId + "-help"}>
            Pin arguments and shape results for read-only tools. Keys are "*" or a tool marked
            read-only. Changing the policy later needs a new approval.
          </small>
          <textarea
            id={policyId}
            aria-invalid={policyError ? true : undefined}
            aria-describedby={policyId + "-help" + (policyError ? " " + policyId + "-error" : "")}
            value={policyText}
            placeholder='{"tools": {"*": {"result": {"reject_binary": true}}}}'
            rows={6}
            spellCheck={false}
            onChange={(event) => {
              setPolicyText(event.currentTarget.value);
              setPolicyError("");
            }}
          />
          {policyError && (
            <small className="field-error" id={policyId + "-error"} role="alert">
              {policyError}
            </small>
          )}
        </div>
        <button className="button primary mcp-back" disabled={!count}>
          Save tool access
        </button>
      </fieldset>
    </form>
  );
}
