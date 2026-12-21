// Access declarations used only by SDK and Rust host tests. Each one shows a
// supported credential pattern. Host tests pair them with a fixture approval;
// none is approved for production.
import { credential, defineAccess, http } from "../../access";

const API = "https://api.fixture.example";

/** OAuth with refresh, REST reads, a POST-based search, GraphQL and one write. */
export const oauth = defineAccess({
  plugin: "http_fixture",
  origins: [API],
  credential: credential.oauth2({
    authorizationUrl: "https://auth.fixture.example/oauth/authorize",
    tokenUrl: "https://auth.fixture.example/oauth/token",
    scopes: ["read"],
    writeScopes: ["write"],
  }),
  operations: {
    items: http.get(API, "/v1/projects/{project}/items", { query: ["limit", "state"] }),
    detail: http.get(API, "/v1/projects/{project}/detail", {
      query: ["id"],
      timeoutMs: 500,
      maxBytes: 1024,
    }),
    chooseTeam: http.get(API, "/v1/projects/{project}/teams"),
    log: http.get(API, "/v1/projects/{project}/log", {
      text: {
        redirect_hosts: ["logs.fixture.example", "*.cdn.fixture.example"],
        tail_bytes: 1024,
      },
    }),
    search: http.post("read", API, "/v1/search", { maxBytes: 65536 }),
    graph: http.graphql(
      API,
      "/graphql",
      "query Items($first: Int!) { items(first: $first) { id } }",
    ),
    create: http.post("write", API, "/v1/projects/{project}/items", { timeoutMs: 5000 }),
  },
});

/** Two API keys in two headers, as Datadog requires. */
export const keys = defineAccess({
  plugin: "key_fixture",
  origins: [API],
  credential: credential.apiKey({
    fields: [
      { name: "api_key", label: "API key", kind: "secret", max_bytes: 128 },
      { name: "app_key", label: "Application key", kind: "secret", max_bytes: 128 },
    ],
    headers: [
      { name: "X-Api-Key", field: "api_key" },
      { name: "X-Application-Key", field: "app_key" },
    ],
  }),
  operations: { metrics: http.get(API, "/v1/metrics", { query: ["from"] }) },
});

const GRAPH_QUERY =
  "query Shared($owner: String!, $term: String, $other: String) { items(owner: $owner, term: $term, other: $other) { id } }";

/** A host-held private key exchanged for an installation token, as GitHub Apps do. */
export const signed = defineAccess({
  plugin: "app_fixture",
  origins: [API],
  credential: credential.privateKey({
    issuerLabel: "App ID",
    extraFields: [{ name: "installation", label: "Installation ID", kind: "text", max_bytes: 20 }],
    exchange: {
      origin: API,
      route: "/app/installations/{installation}/access_tokens",
      tokenField: "token",
    },
  }),
  operations: {
    setup: http.get(API, "/app/installations"),
    members: http.get(API, "/members/{owner}"),
    repo: http.get(API, "/repos/{owner}/{repo}"),
    extra: http.get(API, "/extra/{owner}"),
    plain: http.get(API, "/plain/{owner}"),
    graph: http.graphql(API, "/graphql", GRAPH_QUERY),
  },
  connection: {
    resource: "owner",
    oauth: "fixture_oauth",
    discovery: "setup",
    prerequisites: ["members"],
    headers: { "X-Fixture": "yes" },
    exchange_body: { permissions: { contents: "read" } },
    exchange_extra: {
      repo: { permissions: { actions: "read" } },
      extra: { permissions: { deployments: "read" } },
    },
    exhausted_header: "x-fixture-remaining",
    omit: ["url"],
    paths: {},
    citations: {},
    labels: {},
    patterns: { owner: "[a-z0-9-]+", term: "[a-z0-9-]+" },
  },
});

export default [oauth, keys, signed];
