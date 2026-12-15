// bun packages/sdk/agent-build.ts <output.json> [--fixtures]
//
// Writes the reviewed cloud agent contracts for the Rust host. It loads each
// `plugins/<id>/agent.ts` in the repository, so a new adapter needs no change
// here, in build.rs or in Rust. With --fixtures it writes the test fixture's
// contract and, under "setup", the fixture's Apps setup manifest.
import { readdir } from "node:fs/promises";
import { resolve } from "node:path";
import { agentManifest, type AgentContract } from "./agents";
import { setupManifest, type PluginSetup } from "./setup";

const [, , output, flag] = Bun.argv;
if (!output || (flag !== undefined && flag !== "--fixtures"))
  throw new Error("Usage: bun packages/sdk/agent-build.ts <output.json> [--fixtures]");

const root = resolve(import.meta.dir, "../..");

if (flag) {
  const dir = resolve(root, "packages/sdk/fixtures/agent");
  const contract = (await import(`${dir}/agent.ts`)).default as AgentContract;
  const setup = (await import(`${dir}/setup.ts`)).default as PluginSetup;
  const manifest = JSON.parse(agentManifest([contract]));
  manifest.setup = JSON.parse(setupManifest([setup]));
  await Bun.write(output, JSON.stringify(manifest, null, 2) + "\n");
} else {
  const contracts: AgentContract[] = [];
  const dirs = (await readdir(resolve(root, "plugins"), { withFileTypes: true }))
    .filter((d) => d.isDirectory())
    .map((d) => d.name)
    .sort();
  for (const id of dirs) {
    const path = `plugins/${id}/agent.ts`;
    if (!(await Bun.file(resolve(root, path)).exists())) continue;
    const contract = (await import(resolve(root, path))).default as AgentContract;
    if (!contract || contract.id !== id)
      throw new Error(`${path} must default-export defineAgent() for plugin ${id}`);
    contracts.push(contract);
  }
  await Bun.write(output, agentManifest(contracts));
}
