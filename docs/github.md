# GitHub setup

Use a dedicated **GitHub App** with read-only access. By default Hoot authenticates as the installation using an App ID and private key. This path needs no user OAuth, client secret, callback URL or webhook.

## Install and select repositories

1. In [GitHub developer settings](https://github.com/settings/apps), open your GitHub App. For an organization-owned app use the organization's developer settings. Set the homepage to the Hoot dashboard. Leave **Request user authorization (OAuth) during installation** off.
2. Grant **Read-only** repository permissions for **Contents**, **Issues**, **Pull requests** and **Checks**. Metadata access is included. Keep other permissions disabled.
3. Find the app slug in its public URL, `https://github.com/apps/your-app-slug`. In Hoot, open **Apps → GitHub** and enter the slug. Setting `GITHUB_APP_SLUG` on the server prefills this field.
4. Click **Install or configure repositories**. GitHub opens in a new tab. Choose the intended user or organization and **Only select repositories**. Pick the repositories, then **Install** or **Save**. For an existing installation, use **Configure** in the account's installed GitHub Apps settings. If GitHub requests organization approval, wait for an owner to approve it.

The GitHub installation controls which repositories Hoot can read. Adding repositories later expands access in the shared channel. Choose repositories safe for everyone with channel history access and for the selected OpenRouter provider.

## Connect without user OAuth

1. On the app's **General** page, copy the numeric **App ID**. Under **Private keys**, generate a private key and securely store the downloaded PEM file. This credential can authenticate the app across installations. Use a separate app for Hoot. Never paste the key into Slack or commit it to a repository.
2. Return to the Hoot dashboard over HTTPS. Confirm installation, enter the **organization or user login** where the app was installed, select **GitHub App installation** if a choice appears, enter the **App ID** and select the PEM file.
3. Click **Verify and save GitHub App**. Hoot verifies at least one repository is accessible, binds the installation ID and encrypts the credential in PostgreSQL. Hoot signs short-lived JWTs locally and requests read-only installation tokens from GitHub. The PEM file is never sent to OpenRouter or GitHub.
4. Choose a tool-capable model. In **Apps → Review channel access**, add GitHub to the current channel. If Hoot is paused, review all sources and activate. Replacing a shared credential pauses replies for review.

To rotate a key, generate a replacement, reconnect, verify access, then delete the old key on GitHub. To remove access, disconnect GitHub in Hoot and uninstall or revoke the app in GitHub.

## Optional GitHub App user OAuth

For access limited to the intersection of the installation and a dedicated user account, set a callback URL of `https://hoot.example.com/auth/github/callback` using your real HTTPS origin and keep expiring user tokens enabled. Set `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` on the server and restart. After installing the app, choose **GitHub App user authorization (OAuth)** in Hoot. Enter the installation owner and select **Connect with GitHub**. Authorize within ten minutes. This second step never opens a repository picker.

## Ask Hoot

Try “Which repositories can you see?”, “Where is the Slack event handler in hoot?” or “What changed in PR 42 and which checks failed?” Hoot reads GitHub.com through the API. It does not clone repositories, run code, push commits or merge pull requests.

Discovery checks the first 100 installations and up to ten pages of 30 repositories for the selected owner. Code search uses GitHub's default branch index. File reads accept a branch or SHA and return bounded text excerpts. Lists and excerpts can be partial. Check the GitHub App permissions, owner login and repository selection if data is missing. To remove access, disconnect GitHub in Apps and revoke the authorization in GitHub settings.
