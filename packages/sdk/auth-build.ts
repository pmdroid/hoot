// bun packages/sdk/auth-build.ts <output.json>
//
// Writes the credential form manifest for the Rust host. It loads each reviewed
// `plugins/<id>/auth.ts` in the repository, so adding a plugin's credentials
// needs no change here or in build.rs. Only files checked into plugins/ are
// read; user uploads are never discovered or executed.
import { authManifest, type CredentialForm } from "./auth";
import { authForms } from "./auth-discovery";

const [, , output] = Bun.argv;
if (!output) throw new Error("Usage: bun packages/sdk/auth-build.ts <output.json>");
const forms: CredentialForm[] = await authForms();
await Bun.write(output, authManifest(forms));
