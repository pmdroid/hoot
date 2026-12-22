import { expect, test } from "bun:test";
import { auth, authManifest } from "./auth";
import { installation, user } from "./fixtures/setup/github-auth";

// A legacy-style OAuth app registration: comma-separated scopes, an extra
// authorize parameter and no PKCE.
const legacy = auth.oauth2({
  id: "legacy_app",
  provider: "legacy",
  label: "Legacy OAuth",
  authorizationUrl: "https://legacy.example.org/oauth/authorize",
  tokenUrl: "https://api.legacy.example.org/oauth/token",
  scopes: ["read"],
  writeScopes: ["write"],
  separator: ",",
  params: { actor: "app" },
  pkce: false,
});

const example = {
  id: "sample",
  provider: "sample",
  label: "Sample",
  authorizationUrl: "https://example.org/authorize",
  tokenUrl: "https://api.example.org/token",
  scopes: ["issues:read"],
};

test("OAuth registrations retain their declared grant options", () => {
  expect(legacy.auth).toEqual({
    kind: "oauth2",
    authorization_url: "https://legacy.example.org/oauth/authorize",
    token_url: "https://api.legacy.example.org/oauth/token",
    scopes: ["read"],
    write_scopes: ["write"],
    separator: ",",
    params: { actor: "app" },
    pkce: false,
  });
  expect(user.auth.pkce).toBe(true);
  expect(user.auth.scopes).toEqual([]);
  expect(user.auth.token_url).toBe("https://github.com/login/oauth/access_token");
  expect(user.provider).toBe(installation.provider);
  expect(user.id).not.toBe(installation.id);
  expect(installation.fields.find((f) => f.name === "private_key")).toEqual({
    name: "private_key",
    kind: "file",
    accept: ".pem",
    max_bytes: 8192,
    label: "Private key",
  });
});

test("OAuth fields describe inputs and exclude supplied values", () => {
  const options = { ...example, clientSecret: "sample-value" };
  const form = auth.oauth2(options);
  expect(form.auth.pkce).toBe(true);
  expect(form.fields.map((f) => [f.name, f.kind])).toEqual([
    ["client_id", "text"],
    ["client_secret", "secret"],
  ]);
  expect(authManifest([form])).not.toContain("sample-value");
  expect(() => authManifest([form, form])).toThrow();
});

test("reject unsafe endpoints, invalid scopes and overrides of host protocol parameters", () => {
  for (const url of [
    "http://example.org/token",
    "https://user:secret@example.org/token",
    "https://example.org/token?redirect_uri=other",
    "https://example.org/token#fragment",
    "/token",
  ]) {
    expect(() => auth.oauth2({ ...example, tokenUrl: url })).toThrow();
    expect(() => auth.oauth2({ ...example, authorizationUrl: url })).toThrow();
  }
  for (const key of ["state", "redirect_uri", "client_secret", "code_challenge", "scope"]) {
    expect(() => auth.oauth2({ ...example, params: { [key]: "override" } })).toThrow();
  }
  for (const scope of ["read,write", "read write", "", "read\nwrite"]) {
    expect(() => auth.oauth2({ ...example, scopes: [scope] })).toThrow();
  }
  expect(() => auth.oauth2({ ...example, writeScopes: example.scopes })).toThrow();
  expect(() => auth.oauth2({ ...example, id: "../app" })).toThrow();
});
