import { credential, defineAccess, http } from "../../packages/sdk/access";
const origins = [
  "https://api.datadoghq.com",
  "https://api.us3.datadoghq.com",
  "https://api.us5.datadoghq.com",
  "https://api.datadoghq.eu",
  "https://api.ap1.datadoghq.com",
  "https://api.ap2.datadoghq.com",
];
export default defineAccess({
  plugin: "datadog",
  origins,
  credential: credential.apiKey({
    fields: [
      { name: "api_key", label: "DD-API-KEY", kind: "secret", max_bytes: 8192 },
      { name: "application_key", label: "DD-APPLICATION-KEY", kind: "secret", max_bytes: 8192 },
    ],
    headers: [
      { name: "DD-API-KEY", field: "api_key", prefix: "" },
      { name: "DD-APPLICATION-KEY", field: "application_key", prefix: "" },
    ],
  }),
  operations: {
    setup_validate0: http.get(origins[0], "/api/v2/validate_keys", {}),
    setup_validate1: http.get(origins[1], "/api/v2/validate_keys", {}),
    setup_validate2: http.get(origins[2], "/api/v2/validate_keys", {}),
    setup_validate3: http.get(origins[3], "/api/v2/validate_keys", {}),
    setup_validate4: http.get(origins[4], "/api/v2/validate_keys", {}),
    setup_validate5: http.get(origins[5], "/api/v2/validate_keys", {}),
  },
});
