import { build } from "esbuild";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { marked } from "marked";

// Cargo supplies OUT_DIR. Browser tests use the same build in ui/dist.
const output = resolve(process.argv[2] ?? "dist");
await mkdir(output, { recursive: true });
const licenses = await Promise.all(
  ["react", "react-dom", "scheduler", "marked", "lucide-react"].map(
    async (name) => name + "\n" + (await readFile("node_modules/" + name + "/LICENSE", "utf8")),
  ),
);
await build({
  entryPoints: ["src/main.tsx"],
  outfile: resolve(output, "app.js"),
  bundle: true,
  minify: true,
  jsx: "automatic",
  platform: "browser",
  target: "es2022",
  define: { "process.env.NODE_ENV": '"production"' },
  banner: { js: "/*\n" + licenses.join("\n") + "\n*/" },
});

// Only repository Markdown reaches this build step. No runtime Markdown
// renderer, remote scripts or authenticated API calls are needed for help.
const guides = {
  installation: "Installation",
  slack: "Slack",
  recall: "Agent recall",
  openrouter: "OpenRouter",
  linear: "Linear",
  sentry: "Sentry",
  github: "GitHub",
  datadog: "Datadog",
};
for (const [slug, title] of Object.entries(guides)) {
  const md = await readFile("../docs/" + slug + ".md", "utf8");
  const body = marked.parse(md, {
    walkTokens(token) {
      if (token.type === "html" || token.type === "image")
        throw new Error("Unsupported markup in " + slug);
      if (token.type !== "link" || token.href.startsWith("https://")) return;
      const match = /^([a-z]+)\.md$/.exec(token.href);
      if (!match || !Object.hasOwn(guides, match[1]))
        throw new Error("Unknown documentation link " + token.href);
      token.href = "/docs/" + match[1];
    },
  });
  const tabs = Object.entries(guides)
    .map(
      ([name, label]) =>
        '<a href="/docs/' +
        name +
        '"' +
        (slug === name ? ' aria-current="page"' : "") +
        ">" +
        label +
        "</a>",
    )
    .join("");
  const html = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" href="/assets/owl.png">
  <link rel="stylesheet" href="/assets/style.css">
  <title>${title} setup · Hoot</title>
</head>
<body>
  <div id="hoot" class="docs">
    <header><a href="/" class="row brand"><img src="/assets/owl.png" alt="" width="40" height="40">Hoot</a>
      <a href="/" class="button">Open dashboard →</a>
    </header>
    <main>
      <div class="banner"><strong>Setup guides</strong><p>Installation and workspace connections</p></div>
      <nav aria-label="Setup guides">${tabs}</nav>
      <article>${body}</article>
    </main>
  </div>
</body>
</html>`;
  await writeFile(resolve(output, slug + ".html"), html);
}
