import { credential, defineAccess, DESTINATION_ORIGIN } from "@pmdroid/hoot/access";

export default defineAccess({
  plugin: "paws",
  origins: [DESTINATION_ORIGIN],
  destination: { label: "Paws server URL" },
  credential: credential.originOnly(),
  operations: {},
});
