# Publishing @pmdroid/hoot

The SDK has its own version. Hoot builds its bundled plugins from reviewed local source even when npm is unavailable.

## One-time setup

Configure the GitHub environment `npm` on `pmdroid/hoot` to allow deployments only from `main`. Add release reviewers where available. In the npm package settings for `@pmdroid/hoot`, add a [trusted publisher](https://docs.npmjs.com/trusted-publishers/) for GitHub Actions with these exact values.

| Setting           | Value                                                      |
| ----------------- | ---------------------------------------------------------- |
| Owner             | pmdroid                                                    |
| Repository        | hoot                                                       |
| Workflow filename | publish-sdk.yml                                            |
| Environment       | npm                                                        |
| Allowed actions   | Staged publishing, plus direct publishing only if required |

If the package does not exist and npm requires an initial publication to expose these settings, a scope maintainer must bootstrap it before configuring trust. Reserve a separate initial version for that step. Do not store an npm token in GitHub. The publish job uses GitHub-hosted runners, Node 24 and npm 11.5.1 or newer. npm supplies provenance automatically for eligible public repositories and packages.

## Release

1. In `packages/sdk`, run `npm version <version> --no-git-tag-version` to update both package files if needed.
2. Run `npm ci --ignore-scripts && npm test && npm pack && bash smoke.sh` with Node 24 and Bun 1.3.14. Inspect the package contents. Commit the version changes and merge through review.
3. In Actions, select **Publish Hoot SDK → Run workflow**, choose `main` and enter the exact version without a leading v. The build checks the version, tests the SDK and installs the tarball in an isolated consumer. Only the publish job gets OIDC permission. For a trusted publisher restricted to staging, select **Stage on npm for maintainer approval with 2FA**. Approve the tested tarball in npm’s **Staged Packages** tab with 2FA. Otherwise the workflow requests direct publication. Both paths use public access.
4. Check `npm view @pmdroid/hoot@<version> dist.integrity` against the pack output. Published versions cannot be reused.
