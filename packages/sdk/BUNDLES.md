# Author a portable HTTP plugin

Use Bun 1.3.14 and the same exact SDK release for scaffolding and builds.
The CLI executes the author's TypeScript with local privileges. Build only
reviewed sources in a clean environment without secrets. For SDK 0.1.2 run

```sh
bunx @pmdroid/hoot@0.1.2 init queue
cd plugins/queue
npm install --ignore-scripts
bunx @pmdroid/hoot test
bunx @pmdroid/hoot build
```

Commit the lockfile. On other builders use `npm ci --ignore-scripts`.
The scaffold pins the SDK as a development dependency. Replace the example
origin and adapt the files below. The example uses fixture responses only.

| File | Contract |
| --- | --- |
| index.ts | Default `defineHttpPlugin` planner and response projections. Use only the SDK root and relative TypeScript modules under the plugin. |
| access.ts | Default `defineAccess` with HTTPS origins, credential placement and read/write operations. OAuth endpoints, PKCE and scopes live here. |
| setup.ts | Default `defineSetup` with matching credential fields, plain setup instructions and read-only tests and option sources. |
| tools.ts | Default `definePlugin` containing `defineTools`, input and output schemas, examples, capabilities, instructions and explicit `defineSkill` declarations. |
| SKILL.md and skills/*.md | One required default and optional specialists. Each names a subset of the plugin's tools. |
| responses.json | Array of operation, args, response and expected output. Test runs the bundled planner twice per case and checks the schemas and projection. |
| icon.rgba | Optional 64 × 64 raw RGBA8 pixels in row order, with no headers, metadata or scripts. |

Keep secrets, filesystem reads, timestamps, random values and environment
variables out of declarations, source, examples and Markdown. The CLI
packages explicit declarations and bundled code. It cannot detect arbitrary
secrets hardcoded in those inputs. Review the resulting files before signing.
A request for access still requires host approval, live grants, destination
checks and requester confirmation for writes. Loading grants no access.

## Archive v1

`plugin.hoot` is a flat UTF-8 JSON file map capped at 2 MiB. No filesystem
extraction, compression, links or extra entries. Use compact JSON without a
trailing newline, recursively sorted object keys and declared array order.
Use ASCII identifiers and numbers that round-trip identically through
JavaScript and serde_json. The native reader rejects noncanonical encodings.

* `manifest.json` is an object containing format 1, plugin id, numeric
  major.minor.patch package version, entry `plugin.js`, runtime ABI range
  `>=1 <2`, exact sdk version, hashes, tools, setup, access and skills.
  The latter four are the single-provider toolManifest v2, setupManifest v1,
  accessManifest v1 and buildSkills v1 objects. Skills include the resolved
  Markdown bodies and per-guide hashes. The tool revision uses the SDK's
  pretty JSON with a final newline. The skill revision uses the original
  buildSkills metadata field order.
* `plugin.js` is the minified self-contained QuickJS script as a string.
* Optional `icon.rgba` is standard padded base64. The hashes map covers
  the UTF-8 script and decoded icon by filename using lowercase SHA-256.

Pin SHA-256 of **all archive bytes**, including the setup and skill revisions.
Any content change requires a new digest and release. A worker must support
ABI 1, SDK 0.1.x and every nested manifest version. During rolling upgrades
keep the old digest available until eligible workers can serve the new one.
To upgrade, pin the new SDK, refresh the lockfile, check its changelog and
schema versions, bump the plugin version and repeat the fixture and native
checks. A new ABI or incompatible schema requires worker support first.

## Sign and publish

Sign the reviewed bytes with an external Ed25519 key. Keep the private key
outside the build environment. Distribute the trusted public key independently.
For example, on a signing machine with OpenSSL 3 run

```sh
openssl pkey -in "$SIGNING_KEY" -pubout -outform DER -out public.der
openssl pkeyutl -sign -inkey "$SIGNING_KEY" -rawin -in plugin.hoot -out plugin.hoot.sig
hoot check-bundle plugin.hoot public.der plugin.hoot.sig
```

On a worker with only Hoot, use the same check or
`hoot check-bundle plugin.hoot "$TRUSTED_SHA256"` with an independently
reviewed digest. A locally computed checksum alone cannot establish trust.
Both commands validate before loading the entry in bounded QuickJS and print
the archive digest. They do not install, issue requests or enable a plugin.
Use only reviewed code until isolated workers are available.

Set a unique npm name and keep the scaffold's files allowlist. Add
`plugin.hoot.sig` to it for signed releases. Inspect the tarball, then
publish that tarball and attach the identical files to a release.

```sh
tarball=$(npm pack --ignore-scripts --silent)
tar -tzf "$tarball"
tar -xOf "$tarball" package/plugin.hoot | cmp - plugin.hoot
npm publish --ignore-scripts --access public "$tarball"
gh release create v1.0.0 plugin.hoot plugin.hoot.sig --generate-notes
```

The consumer needs only the prebuilt archive and an external trust anchor.
Never run installation scripts to obtain a planner.
