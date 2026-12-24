import { credential, defineAccess, http } from "../../packages/sdk/access";
import { api, downloads, repository } from "../github_code/repository";

export default defineAccess({
  plugin: "github_code_app",
  origins: [api, downloads],
  credential: credential.privateKey({
    issuerLabel: "App ID",
    extraFields: [{ name: "installation", label: "Installation ID", kind: "text", max_bytes: 20 }],
    exchange: {
      origin: api,
      route: "/app/installations/{installation}/access_tokens",
      tokenField: "token",
    },
  }),
  repository: {
    ...repository,
    listing: {
      route: "/installation/repositories",
      itemsPointer: "/repositories",
      namePointer: "/full_name",
    },
  },
  operations: {
    setup_validate: http.get(api, "/installation/repositories", { query: ["per_page"] }),
  },
});
