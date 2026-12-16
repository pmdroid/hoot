import { credential, defineAccess, http } from "../../packages/sdk/access";

const sites = [
  "datadoghq.com",
  "us3.datadoghq.com",
  "us5.datadoghq.com",
  "datadoghq.eu",
  "ap1.datadoghq.com",
  "ap2.datadoghq.com",
];
const origins = sites.map((site) => "https://api." + site);
const mcpOrigins = sites.map((site) => "https://mcp." + site);
const api = origins[0];
const mcpApi = mcpOrigins[0];
const mcpPath = "/api/unstable/mcp-server/mcp";
function regions(path: string) {
  return Object.fromEntries(
    sites.map((site, i) => [
      site,
      {
        origin: origins[i],
        link: path
          ? "https://" + (site.startsWith("datadoghq.") ? "app." : "") + site + "/" + path
          : "",
      },
    ]),
  );
}
function mcpRegions(path: string) {
  return Object.fromEntries(
    sites.map((site, i) => [
      site,
      {
        origin: mcpOrigins[i],
        link: path
          ? "https://" + (site.startsWith("datadoghq.") ? "app." : "") + site + "/" + path
          : "",
      },
    ]),
  );
}
const monitors = http.mcp("read", mcpApi, mcpPath, {
  regions: mcpRegions("monitors/manage"),
  mcpTool: "search_datadog_monitors",
  maxBytes: 1048576,
});
export default defineAccess({
  plugin: "datadog",
  noteLinks: {
    "https://app.datadoghq.com/dashboard/{id}": "Datadog dashboard",
    "https://app.datadoghq.com/dashboard/{id}/{slug}": "Datadog dashboard",
    "https://us3.datadoghq.com/dashboard/{id}": "Datadog dashboard",
    "https://us3.datadoghq.com/dashboard/{id}/{slug}": "Datadog dashboard",
    "https://us5.datadoghq.com/dashboard/{id}": "Datadog dashboard",
    "https://us5.datadoghq.com/dashboard/{id}/{slug}": "Datadog dashboard",
    "https://app.datadoghq.eu/dashboard/{id}": "Datadog dashboard",
    "https://app.datadoghq.eu/dashboard/{id}/{slug}": "Datadog dashboard",
    "https://ap1.datadoghq.com/dashboard/{id}": "Datadog dashboard",
    "https://ap1.datadoghq.com/dashboard/{id}/{slug}": "Datadog dashboard",
    "https://ap2.datadoghq.com/dashboard/{id}": "Datadog dashboard",
    "https://ap2.datadoghq.com/dashboard/{id}/{slug}": "Datadog dashboard",
  },
  origins: [...origins, ...mcpOrigins],
  credential: credential.apiKey({
    fields: [
      { name: "api_key", label: "DD-API-KEY", kind: "secret", max_bytes: 8192 },
      { name: "application_key", label: "DD-APPLICATION-KEY", kind: "secret", max_bytes: 8192 },
    ],
    headers: [
      { name: "DD-API-KEY", field: "api_key", prefix: "" },
      { name: "DD-APPLICATION-KEY", field: "application_key", prefix: "" },
    ],
  }),
  operations: {
    setup_validate: http.get(api, "/api/v2/validate_keys", { regions: regions("") }),
    alerts: { ...monitors, default_read: true },
    monitors,
    monitor: http.get(api, "/api/v1/monitor/{monitor_id}", {
      regions: regions("monitors/manage"),
      query: ["group_states"],
    }),
    metrics: http.get(api, "/api/v1/query", {
      clock: true,
      regions: regions("metric/explorer"),
      query: ["query", "from", "to"],
    }),
    history: http.post("read", api, "/api/v2/events/search", {
      clock: true,
      regions: regions("event/explorer"),
    }),
    logs: http.post("read", api, "/api/v2/logs/events/search", {
      clock: true,
      regions: regions("logs"),
    }),
    traces: http.post("read", api, "/api/v2/spans/events/search", {
      clock: true,
      regions: regions("apm/traces"),
    }),
  },
});
