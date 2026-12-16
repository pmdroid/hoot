// JSON-RPC builders for one approved operation. No network access,
// credentials, URL or client registration enter the QuickJS planner.
const version = "2026-07-28" as const;

function request(method: "tools/list" | "tools/call", params: Record<string, unknown>) {
  return {
    body: {
      jsonrpc: "2.0",
      id: 1,
      method,
      params: {
        ...params,
        _meta: {
          "io.modelcontextprotocol/protocolVersion": version,
          "io.modelcontextprotocol/clientCapabilities": {},
        },
      },
    },
  };
}

export const mcp = {
  version,
  listTools: (cursor?: string) => request("tools/list", cursor === undefined ? {} : { cursor }),
  /** Map each reviewed remote tool to a separate Hoot operation with a fixed name. */
  callTool: (name: string, args: Record<string, unknown>) =>
    request("tools/call", { name, arguments: args }),
  /** Reject mismatched or failed replies without forwarding remote error text. */
  result(reply: unknown): Record<string, unknown> {
    const r = reply as Record<string, unknown> | null;
    if (
      !r ||
      r.jsonrpc !== "2.0" ||
      r.id !== 1 ||
      "error" in r ||
      !r.result ||
      typeof r.result !== "object" ||
      Array.isArray(r.result) ||
      ("isError" in r.result && r.result.isError !== false)
    )
      throw new Error("Invalid or unsuccessful MCP reply");
    return r.result as Record<string, unknown>;
  },
};
