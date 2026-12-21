import { credential, defineAccess, http } from "@pmdroid/hoot/access";

// Set a fixed HTTPS origin/route for the reviewed MCP endpoint.
const origin = "https://api.sample.example";
export default defineAccess({
  plugin: "sample",
  origins: [origin],
  credential: credential.apiKey({
    fields: [{ name: "api_key", kind: "secret", label: "API key", max_bytes: 4096 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  operations: { list: http.mcp("read", origin, "/mcp") },
});
