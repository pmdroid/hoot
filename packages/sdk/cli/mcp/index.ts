import { defineHttpPlugin, mcp } from "@pmdroid/hoot";

export default defineHttpPlugin("sample", {
  list: {
    plan: () => mcp.listTools(),
    project: (data) => {
      const { tools, nextCursor } = mcp.result(data);
      if (!Array.isArray(tools)) throw new Error("Missing MCP tool list");
      const names = tools.slice(0, 20).map((t) => {
        if (typeof t?.name !== "string" || !/^[A-Za-z0-9_.-]{1,128}$/.test(t.name))
          throw new Error("Invalid MCP tool name");
        return t.name;
      });
      return { names, more: tools.length > names.length || !!nextCursor };
    },
  },
});
