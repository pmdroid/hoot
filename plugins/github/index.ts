import { definePlugin } from "../../packages/sdk";
import { operations, projections } from "./projection";
import { read } from "./reads";

export default definePlugin({
  id: "github",
  operations: [...operations, "setup_installations"],
  run(input) {
    if (input.connection) return read(input);
    return projections.run(input);
  },
});
