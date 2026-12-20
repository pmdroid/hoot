import { credential, defineAccess, http } from "@pmdroid/hoot/access";

const origin = "https://mcp.exa.ai";
const mcpTool = "web_search_exa";

export default defineAccess({
  plugin: "exa",
  origins: [origin],
  credential: credential.apiKey({
    fields: [{ name: "api_key", kind: "secret", label: "Exa API key", max_bytes: 256 }],
    headers: [{ name: "x-api-key", field: "api_key" }],
  }),
  operations: {
    search: http.mcp("read", origin, "/mcp", {
      mcpTool,
      publicCitations: true,
      maxBytes: 32768,
      timeoutMs: 10000,
    }),
    connection: http.mcp("read", origin, "/mcp", { mcpTool, maxBytes: 8192, timeoutMs: 10000 }),
  },
});
