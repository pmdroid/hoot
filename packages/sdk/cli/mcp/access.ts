import { credential, defineAccess, http } from "@pmdroid/hoot/access";

// Replace these reviewed destinations and scopes for your MCP server.
const api = "https://api.sample.example";
const route = "/mcp/{gateway}";
export const oauth = {
  authorizationUrl: "https://auth.sample.example/oauth2/authorize",
  tokenUrl: "https://auth.sample.example/oauth2/token",
  scopes: ["mcp", "offline_access"],
  publicClient: true,
  pkce: true,
};
export default defineAccess({
  plugin: "sample",
  origins: [api],
  routeFields: ["gateway"],
  credential: credential.oauth2({ ...oauth, resource: api + route }),
  operations: { list: http.mcp("read", api, route) },
});
