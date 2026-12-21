import { credential, defineAccess, DESTINATION_ORIGIN, http } from "@pmdroid/hoot/access";
const origin = DESTINATION_ORIGIN;

const base = "/api/integrations/hoot/v1";

export default defineAccess({
  plugin: "paws",
  origins: [origin],
  destination: { label: "Paws server URL" },
  credential: credential.apiKey({
    fields: [{ name: "api_key", kind: "secret", label: "Paws integration token", max_bytes: 256 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  operations: {
    connection: http.get(origin, base + "/connection", { maxBytes: 4096 }),
    status: http.get(origin, base + "/issues/{identifier}", {
      argumentPath: true,
      maxBytes: 4096,
    }),
    create: http.post("write", origin, base + "/issues", { maxBytes: 4096 }),
    link_start: http.post("write", origin, base + "/links/start", { maxBytes: 4096 }),
    link_exchange: http.post("write", origin, base + "/links/exchange", { maxBytes: 4096 }),
    link_current: http.get(origin, base + "/links/current", { maxBytes: 4096 }),
    link_revoke: http.post("write", origin, base + "/links/revoke", { maxBytes: 4096 }),
  },
});
