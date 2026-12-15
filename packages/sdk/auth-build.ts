// Explicit list of reviewed declarations. Never discover or execute user uploads.
import { authManifest } from "./auth";
import linear from "../../plugins/linear/auth";
import { installation, user } from "../../plugins/github/auth";

const [, , output] = Bun.argv;
if (!output)
  throw new Error("Usage: bun packages/sdk/auth-build.ts <output.json>");
await Bun.write(output, authManifest([linear, user, installation]));
