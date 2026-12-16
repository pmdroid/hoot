// Linear's Apps card and setup screen. The OAuth form is the existing one in
// auth.ts, so saved grants, refresh tokens and the callback URL carry over.
// API keys keep the legacy "read key, optional write key" path.
import { auth } from "../../packages/sdk/auth";
import { defineSetup, field, section } from "../../packages/sdk/setup";
import oauth from "./auth";
import plugin from "./index";

export const key = auth.apiKey({
  id: "linear_api_key",
  provider: "linear",
  label: "Linear API key",
  keyLabel: "Read API key",
  maxBytes: 4096,
});

export default defineSetup({
  plugin,
  displayName: "Linear",
  icon: {
    path: "M2.886 4.18A11.982 11.982 0 0 1 11.99 0C18.624 0 24 5.376 24 12.009c0 3.64-1.62 6.903-4.18 9.105L2.887 4.18ZM1.817 5.626l16.556 16.556c-.524.33-1.075.62-1.65.866L.951 7.277c.247-.575.537-1.126.866-1.65ZM.322 9.163l14.515 14.515c-.71.172-1.443.282-2.195.322L0 11.358a12 12 0 0 1 .322-2.195Zm-.17 4.862 9.823 9.824a12.02 12.02 0 0 1-9.824-9.824Z",
    color: "#5E6AD2",
  },
  summary: "Discover projects, teams and issues, and make changes a channel participant confirms.",
  category: "issues",
  guide: [
    "Recommended: authorize the shared Linear app. Hoot reads every project and team the app can see, including issues without a project.",
    "Or create a personal API key in Linear under Settings, then Security and access. A read key is enough for investigations.",
    "Allow writes only if everyone in the approved channels may confirm issue changes.",
    "Save, then approve Linear for each channel in Activation.",
  ],
  auth: [
    {
      form: oauth,
      description:
        "Recommended. Hoot refreshes the grant and asks Linear for write consent only when writes are allowed.",
    },
    {
      form: key,
      description: "A personal key. Hoot stores it encrypted and never shows it again.",
    },
  ],
  sections: [
    section({
      id: "writes",
      title: "Issue changes",
      description: "Hoot only changes an issue after a participant confirms it in Slack.",
      fields: [
        field.boolean({
          id: "writes",
          label: "Allow confirmed issue changes",
          help: "Every eligible participant in an approved channel can confirm creating, commenting on and updating issues.",
          visibleWhen: { auth: ["linear"] },
        }),
        field.secret({
          id: "writeKey",
          label: "Separate write key",
          help: "Optional. Leave empty to keep this connection read only.",
          maxBytes: 4096,
          visibleWhen: { auth: ["linear_api_key"] },
        }),
      ],
    }),
  ],
  actions: {
    test: { operation: "setup_teams", label: "List teams" },
    rotate: {
      confirm: "Replace the saved Linear key? Running investigations keep the current one.",
    },
    disconnect: {
      confirm:
        "Disconnect Linear? Hoot deletes its saved grant or keys and stops sharing Linear with every channel.",
    },
  },
});
