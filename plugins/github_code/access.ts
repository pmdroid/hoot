import { credential, defineAccess, http } from "../../packages/sdk/access";

import { api, downloads, repository } from "./repository";

export default defineAccess({
  plugin: "github_code",
  origins: [api, downloads],
  credential: credential.apiKey({
    fields: [{ name: "api_key", label: "GitHub token", kind: "secret", max_bytes: 1024 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  repository,
  operations: {
    setup_validate: http.get(api, "/user"),
  },
});
