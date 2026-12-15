import { credential, defineAccess, http } from "../../packages/sdk/access";
const origins = ["https://sentry.io"];
export default defineAccess({
  plugin: "sentry",
  origins,
  credential: credential.apiKey({
    fields: [{ name: "api_key", label: "Authorization", kind: "secret", max_bytes: 8192 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  operations: {
    setup_organizations: http.get(origins[0], "/api/0/organizations/", {
      query: ["cursor", "per_page"],
      maxBytes: 1048576,
    }),
    setup_projects: http.get(origins[0], "/api/0/organizations/{org}/projects/", {
      query: ["cursor", "per_page"],
      maxBytes: 1048576,
    }),
    setup_environments: http.get(origins[0], "/api/0/projects/{org}/{project}/environments/", {
      query: ["cursor", "per_page"],
      maxBytes: 1048576,
    }),
  },
});
