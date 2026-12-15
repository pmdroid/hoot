// Reviewed manifest discovery for credential forms. Used by auth-build.ts and
// its tests. Plugins are visited in directory-name order. Within a plugin the
// default export decides the order: one form or an array of forms.
import { readdir } from "node:fs/promises";
import { resolve } from "node:path";
import type { CredentialForm } from "./auth";
import { isPluginId } from "./identity";

const ROOT = resolve(import.meta.dir, "../..");

function isForm(value: unknown): value is CredentialForm {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as CredentialForm).id === "string" &&
    typeof (value as CredentialForm).provider === "string" &&
    Array.isArray((value as CredentialForm).fields) &&
    typeof (value as CredentialForm).auth === "object"
  );
}

/** Forms declared by one `plugins/<id>/auth.ts` module. */
export function formsOf(
  path: string,
  id: string,
  module: Record<string, unknown>,
): CredentialForm[] {
  const declared = module.default;
  const forms = Array.isArray(declared) ? declared : [declared];
  if (!forms.length || !forms.every(isForm))
    throw new Error(`${path} must default-export a credential form or an array of forms`);
  // A named form that the default export leaves out would silently vanish.
  for (const [name, value] of Object.entries(module))
    if (name !== "default" && isForm(value) && !forms.includes(value))
      throw new Error(`${path} exports ${name}, but its default export does not list it`);
  for (const form of forms)
    if (form.provider !== id)
      throw new Error(`${path} declares ${form.id} for provider ${form.provider}, expected ${id}`);
  return forms;
}

/** Every reviewed credential form under `plugins/`. */
export async function authForms(root = ROOT): Promise<CredentialForm[]> {
  const dirs = (await readdir(resolve(root, "plugins"), { withFileTypes: true }))
    .filter((d) => d.isDirectory())
    .map((d) => d.name)
    .sort();
  const forms: CredentialForm[] = [];
  for (const id of dirs) {
    const path = `plugins/${id}/auth.ts`;
    if (!(await Bun.file(resolve(root, path)).exists())) continue;
    if (!isPluginId(id)) throw new Error(`${path} is in a directory that is not a plugin id`);
    forms.push(...formsOf(path, id, await import(resolve(root, path))));
  }
  return forms;
}
