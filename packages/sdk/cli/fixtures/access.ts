import { credential, defineAccess, http } from "@pmdroid/hoot/access";
const api = "https://api.sample.example";
export default defineAccess({
  plugin: "sample",
  origins: [api],
  credential: credential.apiKey({
    fields: [{ name: "api_key", kind: "secret", label: "API key", max_bytes: 4096 }],
    headers: [{ name: "X-Api-Key", field: "api_key" }],
  }),
  operations: { items: http.get(api, "/items"), alerts: http.get(api, "/alerts") },
});
