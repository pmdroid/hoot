import starters from "../../src/settings/mcp-starters.json";

export const githubIcon = starters.find(({ id }) => id === "github")?.icon;
