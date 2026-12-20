import { auth } from "@pmdroid/hoot/auth";
import { defineSetup } from "@pmdroid/hoot/setup";
import plugin from "./index.js";

export default defineSetup({
  plugin,
  displayName: "Exa",
  category: "other",
  icon: {
    path: "M10 2a8 8 0 1 0 4.9 14.3L20.6 22l1.4-1.4-5.7-5.7A8 8 0 0 0 10 2zm0 2a6 6 0 1 1 0 12 6 6 0 0 1 0-12z",
    color: "#346BF3",
  },
  summary: "Search the public web and cite results with short excerpts.",
  guide: [
    "Use a dedicated key from your Exa dashboard. Hoot stores it encrypted.",
    "Testing the connection runs one fixed public search and can count toward Exa usage.",
    "Enable read access only in approved channels. Send public search terms, not private messages or internal identifiers.",
  ],
  auth: [
    auth.apiKey({
      provider: "exa",
      id: "exa",
      label: "Exa API key",
      keyLabel: "Exa API key",
      maxBytes: 256,
    }),
  ],
  sections: [],
  actions: { test: { operation: "connection" } },
});
