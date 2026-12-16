import { auth } from "@pmdroid/hoot/auth";
import { defineSetup } from "@pmdroid/hoot/setup";
import plugin from "./index.js";
export default defineSetup({
  plugin,
  displayName: "Cursor Cloud Agents",
  category: "agents",
  summary: "Delegate GitHub changes to Cursor and inspect runs and pull requests.",
  guide: [
    "Connect the intended GitHub repositories to Cursor Cloud Agents.",
    "Use a dedicated Cloud Agents API key. All shared channels can see this account’s agents and repositories.",
    "Grant writes only to channels allowed to start billable work and cancel runs.",
  ],
  auth: [auth.apiKey({ provider: "cursor", id: "cursor", label: "API key" })],
  sections: [],
  actions: { test: { operation: "models" } },
});
