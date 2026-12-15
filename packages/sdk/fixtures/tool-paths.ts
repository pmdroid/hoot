import { resolve } from "node:path";
const root = resolve(import.meta.dir, "../../..");
export const FIXTURES = [
  // This fixture wraps the bundled provider, which minimal builds may omit.
  ...((await Bun.file(resolve(root, "plugins/datadog/tools.ts")).exists())
    ? ["packages/sdk/fixtures/skills/tools.ts"]
    : []),
  "packages/sdk/fixtures/graphql/tools.ts",
  "packages/sdk/fixtures/memo/guides.ts",
  "packages/sdk/fixtures/http/tools.ts",
];
