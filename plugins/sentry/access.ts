import { credential, defineAccess, http } from "../../packages/sdk/access";

const origin = "https://sentry.io";
const get = (path: string, query: string[] = [], maxBytes = 256 * 1024) =>
  http.get(origin, "/api/0" + path, { query, maxBytes });
const directory = (path: string) => get(path, ["cursor"], 1024 * 1024);
const org = "/organizations/{org}";
const project = "/projects/{org}/{project}";
const window = ["project", "environment", "start", "end", "query", "sort"];

export default defineAccess({
  plugin: "sentry",
  origins: [origin],
  credential: credential.apiKey({
    fields: [{ name: "api_key", label: "Authorization", kind: "secret", max_bytes: 8192 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  operations: {
    setup_organizations: http.get(origin, "/api/0/organizations/", {
      query: ["cursor", "per_page"],
      maxBytes: 1048576,
    }),
    setup_projects: http.get(origin, "/api/0/organizations/{org}/projects/", {
      query: ["cursor", "per_page"],
      maxBytes: 1048576,
    }),
    setup_environments: http.get(origin, "/api/0/projects/{org}/{project}/environments/", {
      query: ["cursor", "per_page"],
      maxBytes: 1048576,
    }),
    organizations: directory("/organizations/"),
    projects: directory(org + "/projects/"),
    environments: directory(project + "/environments/"),
    resolve: get(project + "/", [], 512 * 1024),
    environment: get(project + "/environments/{environment}/", [], 512 * 1024),
    issues: get(org + "/issues/", [...window, "limit"], 512 * 1024),
    details: get(org + "/issues/{issue}/", ["environment"]),
    events: get(org + "/events/", [...window, "dataset", "field", "per_page"]),
    stack: get(project + "/events/{event}/", ["environment"]),
    release: get(project + "/releases/{version}/"),
    deploys: get(org + "/releases/{version}/deploys/"),
    releases: get(project + "/releases/", ["per_page", "cursor"]),
  },
});
