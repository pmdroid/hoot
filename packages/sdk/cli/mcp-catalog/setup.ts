import { auth } from "@pmdroid/hoot/auth";
import { defineSetup } from "@pmdroid/hoot/setup";
import plugin from "./index.js";

export default defineSetup({
  plugin,
  displayName: "sample MCP",
  summary: "Discover tools advertised by the configured MCP server.",
  guide: ["Create a scoped API key for this MCP server and enter it here."],
  auth: [auth.apiKey({ provider: "sample", id: "sample", label: "API key" })],
  actions: { test: { operation: "list" } },
});
