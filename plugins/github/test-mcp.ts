/** Helpers for plugin tests exercising hosted MCP envelopes. */
export function mcp(value: unknown) {
  return {
    jsonrpc: "2.0",
    id: 1,
    result: { content: [{ type: "text", text: JSON.stringify(value) }] },
  };
}

export function mcpFile(
  owner: string,
  repo: string,
  path: string,
  sha: string,
  blobSha: string,
  text: string,
) {
  const encoded = path
    .split("/")
    .map((part) =>
      encodeURIComponent(part).replace(
        /[!'()*]/g,
        (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`,
      ),
    )
    .join("/");
  return {
    jsonrpc: "2.0",
    id: 1,
    result: {
      content: [
        { type: "text", text: `successfully downloaded text file (SHA: ${blobSha})` },
        {
          type: "resource",
          resource: {
            uri: `repo://${owner}/${repo}/sha/${sha}/contents/${encoded}`,
            mimeType: "text/plain; charset=utf-8",
            text,
          },
        },
      ],
    },
  };
}
