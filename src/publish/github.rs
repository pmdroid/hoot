//! A fixed-origin GitHub Git Data client. The only mutable operations are
//! **create** ref and **create** PR. Neither can update an existing branch.
use super::*;
use crate::sandbox::seed::valid_revision;
use reqwest::{RequestBuilder, StatusCode};
use std::time::Duration;

pub(super) enum Scope<'a> {
    Channel(&'a App, &'a Job, Option<&'a Approved>),
    Branch(&'a App, &'a Job),
    Watch(&'a App, &'a str),
    #[cfg(test)]
    Mock {
        allowed: bool,
    },
}

pub(super) struct Client<'a> {
    pub(super) scope: Scope<'a>,
    pub(super) http: &'a reqwest::Client,
    pub(super) token: Zeroizing<String>,
    pub(super) repository: &'a str,
    pub(super) endpoint: String,
}

pub(super) struct Review<'a> {
    pub id: Uuid,
    pub repository_id: u64,
    pub base: &'a str,
    pub target: &'a str,
    pub branch: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub requester: Option<&'a str>,
    pub draft: bool,
}

fn description(r: &Review<'_>) -> String {
    let text = r.body.replace("\r\n", "\n");
    let balanced = text.matches('`').count().is_multiple_of(2);
    let text = text
        .split('`')
        .enumerate()
        .map(|(at, part)| match balanced && at % 2 == 1 {
            true => part.to_owned(),
            false => part.replace('@', "@\u{200b}"),
        })
        .collect::<Vec<_>>()
        .join("`");
    let by = r.requester.map(plain_name).filter(|name| !name.is_empty());
    let by = by.map(|name| format!(" by {name}")).unwrap_or_default();
    format!(
        "{}\n\nWritten by Hoot, an AI agent, for a request{by} in Slack.\n\n<!-- hoot-proposal:{} -->",
        text.trim(),
        r.id
    )
}

fn plain_name(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || " .-'".contains(*c))
        .take(80)
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) const ORIGIN: &str = "https://api.github.com";

fn sha(value: &Value) -> Result<&str> {
    value["sha"]
        .as_str()
        .filter(|s| valid_revision(s))
        .context("invalid GitHub object ID")
}

async fn body(mut response: reqwest::Response) -> Result<Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 2 * 1024 * 1024,
            "oversize GitHub response"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

async fn ensure_ok(response: reqwest::Response) -> Option<Value> {
    match response.status().is_success() {
        true => body(response).await.ok(),
        false => None,
    }
}

impl<'a> Client<'a> {
    pub(super) async fn new(
        app: &'a App,
        job: &'a Job,
        provider: &str,
        repository: &'a str,
        grant: &str,
        approved: Option<&'a Approved>,
    ) -> Result<Self> {
        let (token, revision) = access(app, job, provider, repository)
            .await
            .context("GitHub writes disabled")?;
        ensure!(revision == grant, "GitHub write grant changed");
        let origin = ORIGIN;
        #[cfg(test)]
        let origin = app.broker_endpoint.as_deref().unwrap_or(origin);
        Ok(Self {
            scope: Scope::Channel(app, job, approved),
            http: &app.egress,
            token,
            repository,
            endpoint: format!("{origin}/repos/{repository}"),
        })
    }

    pub(super) async fn for_watch(
        app: &'a App,
        channel: &'a str,
        provider: &str,
        repository: &'a str,
    ) -> Result<Self> {
        ensure!(hosted(provider), "not a GitHub repository provider");
        let (token, _) = credential(app, provider)
            .await
            .context("GitHub credential unavailable")?;
        let origin = ORIGIN;
        #[cfg(test)]
        let origin = app.broker_endpoint.as_deref().unwrap_or(origin);
        Ok(Self {
            scope: Scope::Watch(app, channel),
            http: &app.egress,
            token,
            repository,
            endpoint: format!("{origin}/repos/{repository}"),
        })
    }

    async fn check(&self, write: bool) -> Result<()> {
        match self.scope {
            Scope::Watch(app, channel) => {
                if !crate::channels::network_allowed(
                    app,
                    &app.config.team_id,
                    app.config.generation,
                    channel,
                    ORIGIN,
                )
                .await?
                {
                    anyhow::bail!("GitHub destination restricted");
                }
                let active: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT 1 FROM channel_settings c
                        JOIN workspace w USING(team_id, generation)
                        WHERE c.team_id=$1 AND c.generation=$2 AND c.channel=$3
                          AND w.active AND c.active
                    )",
                )
                .bind(&app.config.team_id)
                .bind(app.config.generation)
                .bind(channel)
                .fetch_one(&app.db)
                .await?;
                ensure!(active, "channel or workspace is paused");
                return Ok(());
            }
            #[cfg(test)]
            Scope::Mock { allowed } => {
                ensure!(!write || allowed, "write revoked");
                return Ok(());
            }
            Scope::Channel(..) | Scope::Branch(..) => {}
        }
        let (app, job, approved) = match self.scope {
            Scope::Channel(app, job, approved) => (app, job, approved),
            Scope::Branch(app, job) => (app, job, None),
            Scope::Watch(..) => unreachable!(),
            #[cfg(test)]
            Scope::Mock { .. } => unreachable!(),
        };
        if !crate::channels::network_allowed(
            app,
            &job.team_id,
            job.generation,
            &job.channel,
            ORIGIN,
        )
        .await?
        {
            let _ = crate::channels::audit_network_denied(app, job, "destination_restricted").await;
            anyhow::bail!("GitHub destination restricted");
        }
        if write && matches!(self.scope, Scope::Branch(..)) {
            ensure!(proposals::offered(app, job).await, "not available");
            crate::worker::authorized(app, job, &[crate::policy::Operation::Deliver]).await?;
        } else if write {
            proposals::recheck(app, job, approved.context("missing approval")?).await?;
        }
        Ok(())
    }

    async fn get(&self, path: &str) -> Result<RequestBuilder> {
        self.check(false).await?;
        Ok(self
            .http
            .get(format!("{}{path}", self.endpoint))
            .bearer_auth(self.token.as_str())
            .timeout(Duration::from_secs(8)))
    }

    async fn post(&self, path: &str, data: &Value) -> Result<RequestBuilder> {
        self.check(true).await?;
        Ok(self
            .http
            .post(format!("{}{path}", self.endpoint))
            .bearer_auth(self.token.as_str())
            .timeout(Duration::from_secs(8))
            .json(data))
    }

    async fn patch(&self, path: &str, data: &Value) -> Result<RequestBuilder> {
        self.check(true).await?;
        Ok(self
            .http
            .patch(format!("{}{path}", self.endpoint))
            .bearer_auth(self.token.as_str())
            .timeout(Duration::from_secs(8))
            .json(data))
    }

    fn api_origin(&self) -> Result<&str> {
        self.endpoint
            .split("/repos/")
            .next()
            .filter(|s| !s.is_empty())
            .context("invalid GitHub endpoint")
    }

    async fn read(&self, path: &str) -> Result<Value> {
        let response = self.get(path).await?.send().await?;
        ensure!(response.status() == StatusCode::OK, "GitHub read refused");
        body(response).await
    }

    async fn head(&self, name: &str) -> Result<Option<String>> {
        // Default branches can contain slashes, but cannot choose another
        // route, query string, fragment or URL when used in this fixed URL.
        ensure!(
            name.split('/').all(|s| !s.is_empty()
                && !matches!(s, "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))),
            "unsupported GitHub branch name"
        );
        let response = self
            .get(&format!("/git/ref/heads/{name}"))
            .await?
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        ensure!(
            response.status() == StatusCode::OK,
            "GitHub ref unavailable"
        );
        let data = body(response).await?;
        ensure!(
            data["ref"] == format!("refs/heads/{name}") && data["object"]["type"] == "commit",
            "unexpected GitHub ref"
        );
        Ok(Some(sha(&data["object"])?.to_owned()))
    }

    pub(super) async fn known_labels(&self, wanted: &[String]) -> Result<()> {
        if wanted.is_empty() {
            return Ok(());
        }
        let data = self.read("/labels?per_page=100").await?;
        let known: Vec<&str> = data
            .as_array()
            .context("invalid GitHub label list")?
            .iter()
            .filter_map(|label| label["name"].as_str())
            .collect();
        for label in wanted {
            ensure!(
                known.iter().any(|name| name.eq_ignore_ascii_case(label)),
                "unknown label {label}; this repository has: {}",
                known.join(", ")
            );
        }
        Ok(())
    }

    async fn login(&self) -> Option<String> {
        self.check(false).await.ok()?;
        let origin = self.endpoint.split("/repos/").next()?;
        let response = self
            .http
            .get(format!("{origin}/user"))
            .bearer_auth(self.token.as_str())
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .ok()?;
        ensure_ok(response).await?["login"]
            .as_str()
            .map(str::to_owned)
    }

    async fn add(&self, path: &str, data: Value) -> Option<Value> {
        let response = self.post(path, &data).await.ok()?.send().await.ok()?;
        ensure_ok(response).await
    }

    pub(super) async fn tag(
        &self,
        number: u64,
        labels: &[String],
        assignees: &[String],
    ) -> Option<String> {
        let mut problems = Vec::new();
        let path = format!("/issues/{number}/labels");
        if !labels.is_empty() && self.add(&path, json!({"labels":labels})).await.is_none() {
            problems.push("GitHub did not add the labels.".to_owned());
        }
        let assignees = match assignees {
            [] => self.login().await.into_iter().collect(),
            named => named.to_vec(),
        };
        let path = format!("/issues/{number}/assignees");
        let added = match assignees.is_empty() {
            true => None,
            false => self.add(&path, json!({"assignees":assignees})).await,
        };
        let missing: Vec<&str> = assignees
            .iter()
            .filter(|login| {
                !added.as_ref().is_some_and(|issue| {
                    issue["assignees"].as_array().is_some_and(|list| {
                        list.iter().any(|user| {
                            user["login"]
                                .as_str()
                                .is_some_and(|name| name.eq_ignore_ascii_case(login))
                        })
                    })
                })
            })
            .map(String::as_str)
            .collect();
        if assignees.is_empty() {
            problems.push("GitHub did not name an owner to assign.".to_owned());
        } else if !missing.is_empty() {
            problems.push(format!("GitHub did not assign {}.", missing.join(", ")));
        }
        (!problems.is_empty()).then(|| problems.join(" "))
    }

    pub(super) async fn target(&self, base: &str) -> Result<(String, u64)> {
        let repo = self.read("").await?;
        ensure!(
            repo["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(self.repository))
                && repo["permissions"]["push"] == true
                && repo["archived"] == false
                && repo["disabled"] == false,
            "GitHub repository or write access changed"
        );
        let id = repo["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .context("missing GitHub repository ID")?;
        let branch = repo["default_branch"]
            .as_str()
            .context("missing GitHub default branch")?;
        ensure!(self.head(branch).await?.as_deref() == Some(base), Conflict);
        Ok((branch.to_owned(), id))
    }

    async fn current(&self, review: &Review<'_>) -> Result<()> {
        let (target, id) = self.target(review.base).await?;
        ensure!(
            target == review.target && id == review.repository_id && review.branch != target,
            Conflict
        );
        Ok(())
    }

    /// Only unreachable objects are created here. Neither is retried after
    /// an ambiguous response because its SHA would be unknown.
    pub(super) async fn prepare(&self, r: &Review<'_>, updates: Vec<Value>) -> Result<String> {
        self.current(r).await?;
        ensure!(self.head(r.branch).await?.is_none(), Conflict);
        let base = self.read(&format!("/git/commits/{}", r.base)).await?;
        ensure!(sha(&base)? == r.base, "GitHub base object changed");
        let data = json!({"base_tree":sha(&base["tree"])?, "tree":updates});
        let response = self.post("/git/trees", &data).await?.send().await?;
        ensure!(
            response.status() == StatusCode::CREATED,
            "GitHub tree refused with HTTP {}",
            response.status().as_u16()
        );
        let tree = body(response).await?;
        let tree_id = sha(&tree)?;
        let message = format!("{}\n\nHoot-Proposal: {}", r.title, r.id);
        let commit = json!({"message":message, "parents":[r.base], "tree":tree_id});
        self.current(r).await?;
        let response = self.post("/git/commits", &commit).await?.send().await?;
        ensure!(
            response.status() == StatusCode::CREATED,
            "GitHub commit refused"
        );
        let created = body(response).await?;
        ensure!(
            created["message"] == message
                && sha(&created["tree"])? == tree_id
                && created["parents"]
                    .as_array()
                    .is_some_and(|parents| parents.len() == 1)
                && sha(&created["parents"][0])? == r.base,
            "GitHub commit mismatch"
        );
        Ok(sha(&created)?.to_owned())
    }

    async fn open_for(&self, branch: &str) -> Result<Option<u64>> {
        let owner = self
            .repository
            .split_once('/')
            .context("invalid repository")?
            .0;
        let response = self
            .get("/pulls")
            .await?
            .query(&[("state", "all"), ("head", &format!("{owner}:{branch}"))])
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::OK,
            "GitHub PR lookup refused"
        );
        let data = body(response).await?;
        Ok(data
            .as_array()
            .context("invalid GitHub PR list")?
            .iter()
            .find(|pr| pr["state"] == "open")
            .and_then(|pr| pr["number"].as_u64()))
    }

    pub(super) async fn open_branch(
        &self,
        id: Uuid,
        branch: &str,
        title: &str,
        text: &str,
        requester: Option<&str>,
        draft: bool,
    ) -> Result<(u64, u64, String, String)> {
        let repo = self.read("").await?;
        let repository_id = repo["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .context("missing GitHub repository ID")?;
        let target = repo["default_branch"]
            .as_str()
            .context("missing GitHub default branch")?;
        ensure!(branch != target, "push to another branch first");
        let head_sha = self
            .head(branch)
            .await?
            .context("the branch is not on GitHub; push it first")?;
        if let Some(number) = self.open_for(branch).await? {
            return Ok((number, repository_id, head_sha, target.to_owned()));
        }
        let review = Review {
            id,
            repository_id,
            base: "",
            target,
            branch,
            title,
            body: text,
            requester,
            draft,
        };
        let mut pull =
            json!({"title":title, "body":description(&review), "head":branch, "base":target});
        if draft {
            pull["draft"] = json!(true);
        }
        self.create("/pulls", &pull).await?;
        let number = self
            .open_for(branch)
            .await?
            .context("GitHub did not open the pull request")?;
        Ok((number, repository_id, head_sha, target.to_owned()))
    }

    /// Search *all* states so a closed, replaced, retargeted or otherwise
    /// divergent proposal can never cause a second PR.
    async fn existing(
        &self,
        r: &Review<'_>,
        commit: &str,
        description: &str,
    ) -> Result<Option<u64>> {
        let owner = self
            .repository
            .split_once('/')
            .context("invalid repository")?
            .0;
        let response = self
            .get("/pulls")
            .await?
            .query(&[("state", "all"), ("head", &format!("{owner}:{}", r.branch))])
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::OK,
            "GitHub PR lookup refused"
        );
        let data = body(response).await?;
        let pulls = data.as_array().context("invalid GitHub PR list")?;
        if pulls.is_empty() {
            return Ok(None);
        }
        let pr = &pulls[0];
        ensure!(
            pulls.len() == 1
                && pr["state"] == "open"
                && pr["title"] == r.title
                && pr["body"] == description
                && pr["head"]["ref"] == r.branch
                && pr["head"]["sha"] == commit
                && pr["head"]["repo"]["id"] == r.repository_id
                && pr["base"]["repo"]["id"] == r.repository_id
                && pr["base"]["ref"] == r.target
                && pr["base"]["sha"] == r.base,
            Conflict
        );
        Ok(Some(
            pr["number"]
                .as_u64()
                .filter(|n| *n > 0)
                .context("invalid GitHub PR number")?,
        ))
    }

    /// A lost response can mean success. Re-read the ref and PR after every
    /// request, and retry an ambiguous operation only if it is still missing.
    /// A definite rejection, redirect or malformed read never permits retry.
    async fn create(&self, path: &str, data: &Value) -> Result<bool> {
        let Ok(response) = self.post(path, data).await?.send().await else {
            return Ok(true);
        };
        let status = response.status();
        ensure!(
            status == StatusCode::CREATED
                || status.is_server_error()
                || matches!(
                    status,
                    StatusCode::CONFLICT
                        | StatusCode::UNPROCESSABLE_ENTITY
                        | StatusCode::REQUEST_TIMEOUT
                ),
            "GitHub write refused with HTTP {}",
            status.as_u16()
        );
        Ok(status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT)
    }

    pub(super) async fn open(&self, r: &Review<'_>, commit: &str) -> Result<u64> {
        let reference = json!({"ref":format!("refs/heads/{}", r.branch), "sha":commit});
        let description = description(r);
        let mut pull =
            json!({"title":r.title, "body":description, "head":r.branch, "base":r.target});
        if r.draft {
            pull["draft"] = json!(true);
        }
        let mut branch_seen = false;
        // Each create gets one attempt plus at most one retry. The last
        // pass can only observe the resulting PR or fail closed.
        let mut attempts = [2, 2];
        for _ in 0..5 {
            self.current(r).await?;
            let head = self.head(r.branch).await?;
            let (step, path, payload) = if let Some(head) = head {
                ensure!(head == commit, Conflict);
                branch_seen = true;
                if let Some(number) = self.existing(r, commit, &description).await? {
                    return Ok(number);
                }
                (1, "/pulls", &pull)
            } else {
                ensure!(!branch_seen, Conflict);
                (0, "/git/refs", &reference)
            };
            ensure!(attempts[step] > 0, "GitHub write outcome unresolved");
            attempts[step] = if self.create(path, payload).await? {
                attempts[step] - 1
            } else {
                0
            };
        }
        anyhow::bail!("GitHub write outcome unresolved")
    }

    async fn check_writable_repo(&self, repository_id: u64) -> Result<()> {
        let repo = self.read("").await?;
        ensure!(
            repo["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(self.repository))
                && repo["id"].as_u64() == Some(repository_id)
                && repo["permissions"]["push"] == true
                && repo["archived"] == false
                && repo["disabled"] == false,
            "GitHub repository or write access changed"
        );
        Ok(())
    }

    /// Create an unreachable follow-up commit on top of `expected_head` for a
    /// Hoot-owned `hoot/*` branch. Never mutates the branch ref.
    pub(super) async fn prepare_followup(
        &self,
        repository_id: u64,
        branch: &str,
        expected_head: &str,
        message: &str,
        updates: Vec<Value>,
    ) -> Result<String> {
        ensure!(
            branch.starts_with("hoot/"),
            "follow-up commits are restricted to Hoot branches"
        );
        ensure!(valid_revision(expected_head), "invalid expected head SHA");
        self.check_writable_repo(repository_id).await?;
        ensure!(
            self.head(branch).await?.as_deref() == Some(expected_head),
            Conflict
        );
        let base = self.read(&format!("/git/commits/{expected_head}")).await?;
        ensure!(sha(&base)? == expected_head, "GitHub base commit changed");
        let data = json!({"base_tree": sha(&base["tree"])?, "tree": updates});
        let response = self.post("/git/trees", &data).await?.send().await?;
        ensure!(
            response.status() == StatusCode::CREATED,
            "GitHub tree refused with HTTP {}",
            response.status().as_u16()
        );
        let tree = body(response).await?;
        let tree_id = sha(&tree)?;
        let commit = json!({"message": message, "parents": [expected_head], "tree": tree_id});
        ensure!(
            self.head(branch).await?.as_deref() == Some(expected_head),
            Conflict
        );
        let response = self.post("/git/commits", &commit).await?.send().await?;
        ensure!(
            response.status() == StatusCode::CREATED,
            "GitHub commit refused"
        );
        let created = body(response).await?;
        ensure!(
            created["message"] == message
                && sha(&created["tree"])? == tree_id
                && created["parents"]
                    .as_array()
                    .is_some_and(|parents| parents.len() == 1)
                && sha(&created["parents"][0])? == expected_head,
            "GitHub commit mismatch"
        );
        Ok(sha(&created)?.to_owned())
    }

    /// Strict non-force fast-forward ref update on a Hoot-owned `hoot/*` branch.
    /// Fails closed with `Conflict` if the remote head moved since `expected_head`.
    pub(super) async fn fast_forward(
        &self,
        repository_id: u64,
        branch: &str,
        expected_head: &str,
        commit: &str,
    ) -> Result<()> {
        ensure!(
            branch.starts_with("hoot/"),
            "fast-forward updates are restricted to Hoot branches"
        );
        ensure!(
            valid_revision(expected_head) && valid_revision(commit),
            "invalid GitHub commit SHA"
        );
        let path = format!("/git/refs/heads/{branch}");
        let payload = json!({"sha": commit, "force": false});
        for attempt in 0..3 {
            self.check_writable_repo(repository_id).await?;
            match self.head(branch).await?.as_deref() {
                Some(head) if head == commit => return Ok(()),
                Some(head) if head == expected_head => {}
                _ => anyhow::bail!(Conflict),
            }
            if attempt == 2 {
                anyhow::bail!("GitHub ref update outcome unresolved");
            }
            let Ok(response) = self.patch(&path, &payload).await?.send().await else {
                continue;
            };
            let status = response.status();
            if status == StatusCode::OK {
                let updated = body(response).await?;
                ensure!(
                    sha(&updated["object"])? == commit,
                    "unexpected GitHub ref after update"
                );
                return Ok(());
            }
            if status == StatusCode::UNPROCESSABLE_ENTITY || status == StatusCode::CONFLICT {
                anyhow::bail!(Conflict);
            }
            ensure!(
                status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT,
                "GitHub ref update refused with HTTP {}",
                status.as_u16()
            );
        }
        anyhow::bail!("GitHub ref update outcome unresolved")
    }

    /// Mark an open Draft pull request ready for review via GitHub GraphQL.
    /// Returns `Ok(true)` if transitioned from draft to ready, `Ok(false)` if already ready.
    pub(super) async fn mark_ready(&self, pr_number: u64) -> Result<bool> {
        let pr = self.read(&format!("/pulls/{pr_number}")).await?;
        ensure!(pr["state"] == "open", "pull request is not open");
        if pr["draft"] != true {
            return Ok(false);
        }
        let node_id = pr["node_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing GitHub pull request node_id")?;
        self.check(true).await?;
        let origin = self.api_origin()?;
        let query = json!({
            "query": "mutation($id: ID!) { markPullRequestReadyForReview(input: { pullRequestId: $id }) { pullRequest { isDraft } } }",
            "variables": { "id": node_id }
        });
        let response = self
            .http
            .post(format!("{origin}/graphql"))
            .bearer_auth(self.token.as_str())
            .timeout(Duration::from_secs(8))
            .json(&query)
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::OK,
            "GitHub mark-ready refused with HTTP {}",
            response.status().as_u16()
        );
        let data = body(response).await?;
        ensure!(
            data["errors"].is_null()
                && data["data"]["markPullRequestReadyForReview"]["pullRequest"]["isDraft"] == false,
            "GitHub did not mark the pull request ready for review"
        );
        Ok(true)
    }

    pub(super) async fn commit_check_runs(&self, commit: &str) -> Result<Value> {
        ensure!(valid_revision(commit), "invalid commit SHA");
        self.read(&format!("/commits/{commit}/check-runs?per_page=100"))
            .await
    }

    pub(super) async fn check_run_annotations(&self, check_run_id: u64) -> Result<Value> {
        self.read(&format!(
            "/check-runs/{check_run_id}/annotations?per_page=50"
        ))
        .await
    }
}
