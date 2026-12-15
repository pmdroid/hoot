import { auth } from "@pmdroid/hoot/auth";
import { defineSetup, field, section } from "@pmdroid/hoot/setup";
import { oauth } from "./access.js";
import plugin from "./index.js";

export default defineSetup({
  plugin,
  displayName: "sample MCP",
  summary: "Inspect tools advertised by the configured MCP gateway.",
  guide: [
    "Register a public OAuth client with the Hoot callback URL.",
    "Enter the client ID and gateway slug, then sign in.",
  ],
  auth: [auth.oauth2({ ...oauth, provider: "sample", id: "sample", label: "OAuth with PKCE" })],
  sections: [
    section({
      id: "target",
      title: "MCP server",
      fields: [
        field.text({
          id: "gateway",
          label: "Gateway slug",
          required: true,
          minLength: 1,
          maxLength: 128,
          pattern: "[A-Za-z0-9_-]+",
        }),
      ],
    }),
  ],
  actions: { test: { operation: "list" } },
});
