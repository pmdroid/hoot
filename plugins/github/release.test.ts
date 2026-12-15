import { test, expect } from "bun:test";
import source from "./release";
test("pin a prebuilt release and reject ambiguous, missing or mismatched assets", () => {
  const name = "team/example";
  const base = "https://api.github.com/repos/team/example/releases";
  const asset = {
    name: "plugin.hoot",
    id: 12,
    url: base + "/assets/12",
    state: "uploaded",
    digest: "sha256:" + "a".repeat(64),
  };
  const meta = {
    id: 1,
    url: base + "/1",
    draft: false,
    prerelease: false,
    assets: [asset],
    tag_name: "v1.0.0",
  };
  const input = { name, version: "v1.0.0" };
  expect(source.resolve(input).url).toBe(base + "/tags/v1.0.0");
  expect(source.resolve({ ...input, metadata: meta }).url).toBe(asset.url);
  for (const patch of [
    { assets: [] },
    { assets: [asset, asset] },
    { tag_name: "v2.0.0" },
    { assets: [{ ...asset, url: "https://other.invalid" }] },
    { draft: true },
    { id: 2 ** 53 },
  ])
    expect(() => source.resolve({ ...input, metadata: { ...meta, ...patch } })).toThrow();
});
