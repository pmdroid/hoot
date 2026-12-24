import { credential, defineAccess, http } from "../../packages/sdk/access";
import { api, downloads, repository } from "../github_code/repository";

export const oauth = {
  authorizationUrl: "https://github.com/login/oauth/authorize",
  tokenUrl: "https://github.com/login/oauth/access_token",
  scopes: ["offline_access"],
};

export default defineAccess({
  plugin: "github_code_oauth",
  origins: [api, downloads, "https://github.com"],
  credential: credential.oauth2(oauth),
  repository,
  operations: { setup_validate: http.get(api, "/user") },
});
