import { credential, defineAccess, http } from "@pmdroid/hoot/access";

const origin = "https://api.exa.ai";

export default defineAccess({
  plugin: "exa",
  origins: [origin],
  credential: credential.apiKey({
    fields: [{ name: "api_key", kind: "secret", label: "Exa API key", max_bytes: 256 }],
    headers: [{ name: "x-api-key", field: "api_key" }],
  }),
  operations: {
    search: http.post("read", origin, "/search", { maxBytes: 32768, timeoutMs: 10000 }),
    connection: http.post("read", origin, "/search", { maxBytes: 8192, timeoutMs: 10000 }),
  },
});
