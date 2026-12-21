import { auth } from "@pmdroid/hoot/auth";
import { defineSetup } from "@pmdroid/hoot/setup";
import plugin from "./index.js";

export default defineSetup({
  plugin,
  displayName: "Exa",
  category: "other",
  // Official standalone blue Exa mark from https://exa.ai/brand, scaled into 24×24.
  icon: {
    path: "M13.7604 1.9842L13.7654 1.9808L22.3096 15.5317L22.3058 15.5368L23 16.6379L23.0008 16.6383L22.1282 19.1279L20.8031 19.5912V19.5937L12.697 22.4286L12.6962 22.4261L12.5272 22.4852H11.4736L11.3094 22.4279V22.4286L3.2032 19.5937V19.5929L1.8726 19.1274L1 16.6379L1.6964 15.533L1.6955 15.5317L9.6543 2.9096H9.6548L10.2401 1.9812L10.2413 1.9821L10.5364 1.514H13.464L13.7604 1.9842ZM12.1416 15.3293C12.0632 15.3301 11.9517 15.3335 11.8363 15.3382L5.2035 17.6588V18.179L11.8141 20.4913H12.1863L18.802 18.1774V17.6588L12.1416 15.3293ZM13.0005 5.3708V13.5148L19.5346 15.8008L19.856 15.3992L13.4513 5.2414L13.0005 5.3708ZM4.1462 15.3959L4.47 15.8003L10.9999 13.5166V5.3708L10.5491 5.2414L4.1462 15.3959Z",
    color: "#1018EB",
  },
  summary: "Search the public web and cite results with short excerpts.",
  guide: [
    "Connect to Exa’s hosted MCP with a dedicated API key. Hoot stores it encrypted.",
    "Testing the connection runs one fixed public search and can count toward Exa usage.",
    "After connecting, use MCP tool catalog to review the tools Exa advertises for your key. Discovery grants no access.",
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
