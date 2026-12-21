import { defineTools } from "@pmdroid/hoot/tools";
import plugin from "./index.js";

export default Object.freeze({
  ...defineTools({
    plugin,
    displayName: "Paws",
    description: "Receive signed Paws notifications for Linear issues delegated through Hoot.",
    tools: [],
  }),
  name: "Paws",
  skills: [],
});
