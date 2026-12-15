// Datadog's Apps card and setup screen: a site and a service account's API
// and application keys. No monitor or other manual ID is needed; tools find
// monitors, logs, metrics and traces themselves.
import { auth } from "../../packages/sdk/auth";
import { defineSetup, field, section } from "../../packages/sdk/setup";
import plugin from "./index";

export const key = auth.apiKey({
  id: "datadog_api_key",
  provider: "datadog",
  label: "Datadog API key",
  maxBytes: 256,
});

export default defineSetup({
  plugin,
  displayName: "Datadog",
  summary: "Investigate monitors, logs, metrics and traces with a read-only service account.",
  category: "observability",
  guide: [
    "In Datadog, create a service account with a read-only role.",
    "Create an API key and an application key for that service account.",
    "Choose the site your Datadog account uses, paste both keys and test the connection.",
    "Save, then approve Datadog for each channel in Activation.",
  ],
  auth: [{ form: key, description: "Hoot stores both keys encrypted and never shows them again." }],
  sections: [
    section({
      id: "account",
      title: "Account",
      fields: [
        field.select({
          id: "site",
          label: "Datadog site",
          help: "The region in your Datadog address.",
          choices: [
            { value: "datadoghq.com", label: "US1 · datadoghq.com" },
            { value: "us3.datadoghq.com", label: "US3 · us3.datadoghq.com" },
            { value: "us5.datadoghq.com", label: "US5 · us5.datadoghq.com" },
            { value: "datadoghq.eu", label: "EU1 · datadoghq.eu" },
            { value: "ap1.datadoghq.com", label: "AP1 · ap1.datadoghq.com" },
            { value: "ap2.datadoghq.com", label: "AP2 · ap2.datadoghq.com" },
          ],
          default: "datadoghq.com",
          required: true,
        }),
        field.secret({
          id: "applicationKey",
          label: "Application key",
          help: "The service account's application key.",
          maxBytes: 256,
          required: true,
        }),
      ],
    }),
  ],
  actions: {
    test: { operation: "setup_validate" },
    rotate: { confirm: "Replace the saved Datadog API key?" },
    disconnect: {
      confirm:
        "Disconnect Datadog? Hoot deletes both keys and stops sharing Datadog with every channel.",
    },
  },
});
