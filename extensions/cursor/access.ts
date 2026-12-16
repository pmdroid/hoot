import { credential, defineAccess, http } from "@pmdroid/hoot/access";
const api = "https://api.cursor.com";
const runs = "/v1/agents/{agent_id}/runs";
const run = runs + "/{run_id}";
export default defineAccess({
  plugin: "cursor",
  noteLinks: { "https://cursor.com/agents/bc-{id}": "Cursor agent run" },
  origins: [api],
  credential: credential.apiKey({
    fields: [{ name: "api_key", kind: "secret", label: "API key", max_bytes: 4096 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  operations: {
    models: http.get(api, "/v1/models"),
    repositories: http.get(api, "/v1/repositories", { timeoutMs: 30000, maxBytes: 1048576 }),
    agents: http.get(api, "/v1/agents", { query: ["limit", "cursor"] }),
    launch: http.post("write", api, "/v1/agents", { timeoutMs: 30000 }),
    status: http.get(api, run, { argumentPath: true, maxBytes: 1048576 }),
    followup: http.post("write", api, runs, { argumentPath: true, timeoutMs: 30000 }),
    cancel: http.post("write", api, run + "/cancel", { argumentPath: true }),
  },
});
