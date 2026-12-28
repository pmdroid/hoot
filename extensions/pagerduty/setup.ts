import { auth } from "@pmdroid/hoot/auth";
import { defineSetup } from "@pmdroid/hoot/setup";
import plugin from "./index.js";

export const keyLabel = "Read-only REST API key with the token= prefix";
export default defineSetup({
  plugin,
  displayName: "PagerDuty",
  summary: "Investigate incidents and look up on-call coverage.",
  guide: [
    "Use a read-only PagerDuty REST API key for the US service region (api.pagerduty.com).",
    "Enter token= followed immediately by the key in the secret field. Hoot supplies the Token authorization scheme.",
    "Share only with channels allowed to read this account’s incidents and schedules.",
  ],
  auth: [auth.apiKey({ provider: "pagerduty", id: "pagerduty", label: "REST API key", keyLabel })],
  sections: [],
  actions: { test: { operation: "oncalls" } },
});
