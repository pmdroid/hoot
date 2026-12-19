import { credential, defineAccess, http } from "@pmdroid/hoot/access";
// Generated as a literal by build.sh. Only the reviewed manifest uses it.
import { origin } from "./origin.js";

const base = "/api/integrations/hoot/v1";

export default defineAccess({
  plugin: "paws",
  origins: [origin],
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
  },
});
