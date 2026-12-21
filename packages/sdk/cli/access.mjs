import assert from "node:assert/strict";
import { accessManifest, defineAccess, ACCESS_VERSION } from "../dist/access.js";

// The broker declarations are structural TypeScript types. Refuse extra
// data (especially credential values) before serializing reviewed source.
function keys(value, allowed) {
  for (const key of Object.keys(value)) assert(allowed.includes(key), "Unknown access property");
}
export function permissions(input, setup) {
  const { version, ...rest } = input;
  assert.equal(version, ACCESS_VERSION);
  const access = defineAccess(rest);
  const c = access.credential;
  const properties = {
    origin_only: [],
    api_key: ["headers"],
    oauth2: [
      "authorization_url",
      "token_url",
      "scopes",
      "write_scopes",
      "pkce",
      "separator",
      "public_client",
      "registration",
      "allow_write_without_scope",
      "resource",
    ],
    private_key: ["algorithm", "lifetime_seconds", "exchange"],
  };
  assert(Object.hasOwn(properties, c.kind), "Unknown credential");
  keys(c, ["kind", "fields", ...properties[c.kind]]);
  for (const field of c.fields) keys(field, ["name", "label", "kind", "max_bytes", "accept"]);
  const notification = setup.notification_setup;
  if (c.kind === "origin_only") {
    assert(
      notification &&
        notification.origin_operation === undefined &&
        notification.action_credentials_label === undefined &&
        !setup.auth.length &&
        !setup.sources.length &&
        !setup.sections.length &&
        !setup.actions.length,
      "Origin-only archives require notification setup without actions or credentials",
    );
  } else if (notification) {
    assert(notification.origin_operation, "Missing notification origin operation");
  }
  for (const name of access.routeFields ?? []) {
    const field = setup.sections.flatMap((section) => section.fields).find((f) => f.id === name);
    assert(
      field?.kind === "text" && field.required && !field.visible_when && !field.multiline,
      "Route fields must be required, unconditional single-line text settings",
    );
  }
  if (c.registration) {
    assert.equal(setup.auth.length, 1);
    assert.equal(setup.auth[0].kind, "oauth2");
  }
  for (const choice of setup.auth) {
    assert.deepEqual(choice.fields, c.fields, "Credential fields differ from setup");
    const { registration, scopes, write_scopes } = c;
    assert.deepEqual(
      choice.oauth,
      registration && { registration, scopes, write_scopes },
      "OAuth registration differs from setup",
    );
  }
  for (const header of c.headers ?? []) keys(header, ["name", "field", "prefix"]);
  if (c.exchange) keys(c.exchange, ["origin", "route", "token_field"]);
  for (const op of Object.values(access.operations))
    keys(op, [
      "access",
      "method",
      "mcp",
      "mcp_tool",
      "origin",
      "route",
      "argument_path",
      "body",
      "graphql",
      "query",
      "max_bytes",
      "timeout_ms",
      "text",
    ]);
  return JSON.parse(accessManifest([access]));
}
