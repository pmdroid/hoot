import { defineReleaseSource } from "../../packages/sdk/release";

const api = "https://api.github.com";
type Asset = { id: number; name: string; state: string; digest: string; url: string };
type Release = {
  id: number;
  url: string;
  tag_name: string;
  assets: Asset[];
  draft: boolean;
  prerelease: boolean;
  body?: string;
};
function identifier(value: number) {
  if (!Number.isSafeInteger(value) || value < 1) throw Error("Invalid release identifier");
  return value;
}
export default defineReleaseSource({
  label: "GitHub release",
  placeholder: "owner/repository",
  origins: [api, "https://release-assets.githubusercontent.com"],
  resolve({ name, version, metadata }) {
    if (
      !/^[a-z0-9][a-z0-9-]{0,38}\/[a-z0-9_][a-z0-9_.-]{0,99}$/i.test(name) ||
      (version && !/^v?\d+\.\d+\.\d+$/.test(version))
    )
      throw Error("Invalid repository or tag");
    const base = api + "/repos/" + name + "/releases";
    if (metadata === undefined) return { url: base + (version ? "/tags/" + version : "/latest") };
    const release = metadata as Release;
    const reference = base + "/" + identifier(release.id);
    if (
      release.url !== reference ||
      release.draft !== false ||
      release.prerelease !== false ||
      (version && version !== release.tag_name)
    )
      throw Error("Release mismatch");
    const matches = release.assets.filter((a) => a.name === "plugin.hoot");
    const asset = matches[0];
    if (
      matches.length !== 1 ||
      asset.state !== "uploaded" ||
      !/^sha256:[a-f0-9]{64}$/.test(asset.digest)
    )
      throw Error("Missing verified asset");
    const url = base + "/assets/" + identifier(asset.id);
    if (asset.url !== url) throw Error("Asset mismatch");
    return {
      url,
      version: release.tag_name.replace(/^v/, ""),
      reference: reference + " · " + url,
      digest: asset.digest.slice(7),
      notes: release.body?.slice(0, 4096) ?? "",
    };
  },
});
