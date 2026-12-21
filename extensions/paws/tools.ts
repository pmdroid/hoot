import { definePlugin } from "@pmdroid/hoot";
import { defineTools } from "@pmdroid/hoot/tools";
import plugin from "./index.js";

export default definePlugin({
  id: "paws",
  name: "Paws",
  tools: defineTools({
    plugin,
    displayName: "Paws",
    description: "Receive signed Paws notifications for Linear issues delegated through Hoot.",
    tools: [],
  }),
  skills: [],
});
