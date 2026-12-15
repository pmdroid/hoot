import { defineAgent } from "../../agents";
import plugin from "./index";
import setup from "./setup";

export default defineAgent({
  plugin,
  setup,
  name: "Agent fixture",
  api: "https://agents.example",
  start: "/v1/tasks",
  status: ["/v1/tasks/{task}/runs/{run}", "/v1/tasks/{task}/runs/{run}/items"],
  headers: { "Fixture-Version": "tasks=v1" },
  web: "https://agents.example/tasks/",
  sideEffects: "The agent may push a branch and open a pull request in the target repository.",
  fields: { channel: "channel", target: "repository", expires: "expiresOn" },
  targetFormat: "repository",
});
