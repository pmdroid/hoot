import { credential, defineAccess, http } from "@pmdroid/hoot/access";
import { keyLabel } from "./setup.js";

const api = "https://api.pagerduty.com";
const query = ["limit", "offset", "since", "until"];
export default defineAccess({
  plugin: "pagerduty",
  origins: [api],
  credential: credential.apiKey({
    fields: [{ name: "api_key", kind: "secret", label: keyLabel, max_bytes: 4096 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Token " }],
  }),
  operations: {
    incidents: http.get(api, "/incidents", { query: [...query, "sort_by"], maxBytes: 1048576 }),
    incident: http.get(api, "/incidents/{incident_id}", { argumentPath: true }),
    oncalls: http.get(api, "/oncalls", { query }),
  },
});
