# GitHub setup

Hoot uses GitHub App OAuth with one shared account. Install the app only on repositories safe to share with the Slack audience and the selected OpenRouter provider. Use a dedicated account with access to the selected repositories. Code excerpts and issue content may include sensitive data. Never store credentials in source.

## Configure the GitHub App

1. In GitHub developer settings, create a **GitHub App**. Set the homepage to your dashboard and the callback URL to `https://hoot.example.com/auth/github/callback` using your real HTTPS origin. Keep expiring user tokens enabled. Webhooks are unnecessary.
2. Grant **read-only** repository permissions for Contents, Issues, Pull requests and Checks. Metadata read access is included. Hoot uses no write permissions.
3. Install the app on the intended organization or user account. Choose **Only select repositories**. Hoot uses the intersection of the installation and the authorizing account's access. Adding repositories to the installation expands visibility for the channel.
4. Set `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` in the Hoot server environment and restart. Use the client ID, not the numeric app ID. Keep the secret out of Slack and the browser.
5. In **Apps → GitHub**, enter the organization or user login, choose **Connect with GitHub** and authorize within ten minutes. Hoot checks repository visibility and stores encrypted access and refresh tokens in PostgreSQL. Tokens refresh automatically.
6. Choose an OpenRouter model with tools. On an active channel, select **Review channel access** and **Add GitHub**. On first setup, review all sources under **Activation**.

## Ask Hoot

Try “Which repositories can you see?”, “Where is the Slack event handler in hoot?” or “What changed in PR 42 and which checks failed?” Hoot reads GitHub.com through the API. It does not clone repositories, run code, push commits or merge pull requests.

Discovery checks the first 100 installations and up to ten pages of 30 repositories for the selected owner. Code search uses GitHub's default branch index. File reads accept a branch or SHA and return bounded text excerpts. Lists and excerpts can be partial. Check the GitHub App permissions, owner login and repository selection if data is missing. To remove access, disconnect GitHub in Apps and revoke the authorization in GitHub settings.
