import { auth } from "@pmdroid/hoot/auth";
import { defineSetup } from "@pmdroid/hoot/setup";
import plugin from "./index.js";
export default defineSetup({
  plugin,
  displayName: "Sample",
  summary: "Inspect queue health.",
  guide: ["Create a read-only key and paste it here."],
  auth: [auth.apiKey({ provider: "sample", id: "sample", label: "API key" })],
  sections: [],
  actions: { test: { operation: "items" } },
});
