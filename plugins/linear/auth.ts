import { auth } from "../../packages/sdk/auth";

export default auth.oauth2({
  id: "linear",
  provider: "linear",
  label: "Linear OAuth",
  authorizationUrl: "https://linear.app/oauth/authorize",
  tokenUrl: "https://api.linear.app/oauth/token",
  scopes: ["read"],
  writeScopes: ["write"],
  separator: ",",
  params: { actor: "app" },
  pkce: false,
});
