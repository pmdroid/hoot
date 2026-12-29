use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine;
use futures_util::StreamExt;
use std::{io, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use zeroize::Zeroizing;

pub(super) const ORIGIN: &str = "https://github.com";
pub(super) const HOST: &str = "http://git.hoot/";
const OPEN: Duration = Duration::from_secs(120);
const HOOK: &str = include_str!("git/pre-receive");
const PUSH_BYTES: &str = "receive.maxInputSize=104857600";

pub(super) struct Mirror {
    root: PathBuf,
    repository: String,
    upstream: String,
    auth: Option<Zeroizing<String>>,
    default_ref: String,
    refresh: tokio::sync::Mutex<()>,
}

impl Drop for Mirror {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(super) async fn pushable(
    app: &crate::App,
    job: &crate::Job,
    target: &super::seed::Target,
) -> Option<axum::Router> {
    if !crate::publish::hosted(&target.provider) || !crate::proposals::offered(app, job).await {
        return None;
    }
    let allowed =
        crate::channels::network_allowed(app, &job.team_id, job.generation, &job.channel, ORIGIN);
    if !allowed.await.unwrap_or(false) {
        return None;
    }
    let (token, _) = crate::publish::access(app, job, &target.provider, &target.repository).await?;
    let upstream = format!("{ORIGIN}/{}.git", target.repository);
    let opened = Mirror::open(&target.repository, upstream, Some(token));
    match tokio::time::timeout(OPEN, opened).await {
        Ok(Ok(mirror)) => Some(mirror.router()),
        _ => {
            tracing::warn!(
                event = "sandbox.git",
                reason = "mirror",
                "git mirror unavailable"
            );
            None
        }
    }
}

pub(super) fn guest_env() -> Vec<(String, String)> {
    let proxy = hoot_sandbox_protocol::outbound::PROXY;
    let config = format!("http.{HOST}.proxy");
    [
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", config.as_str()),
        ("GIT_CONFIG_VALUE_0", proxy),
        ("GIT_AUTHOR_NAME", "Hoot"),
        ("GIT_AUTHOR_EMAIL", "hoot@users.noreply.invalid"),
        ("GIT_COMMITTER_NAME", "Hoot"),
        ("GIT_COMMITTER_EMAIL", "hoot@users.noreply.invalid"),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .to_vec()
}

fn protected() -> String {
    let mut specs: Vec<String> = crate::publish::PROTECTED
        .iter()
        .flat_map(|name| [format!("**/{name}"), format!("**/{name}/**")])
        .collect();
    specs.push("**/jenkinsfile*".into());
    specs
        .iter()
        .map(|spec| format!(":(icase,glob){spec}"))
        .collect::<Vec<_>>()
        .join(" ")
}

impl Mirror {
    pub async fn open(
        repository: &str,
        upstream: String,
        token: Option<Zeroizing<String>>,
    ) -> io::Result<Self> {
        let auth = token.map(|token| {
            let pair = Zeroizing::new(format!("x-access-token:{}", token.as_str()));
            Zeroizing::new(format!(
                "Authorization: Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair.as_bytes())
            ))
        });
        let mut mirror = Self {
            root: std::env::temp_dir().join(format!("hoot-git-{}", uuid::Uuid::new_v4())),
            repository: repository.into(),
            upstream,
            auth,
            default_ref: String::new(),
            refresh: Default::default(),
        };
        tokio::fs::create_dir(&mirror.root).await?;
        mirror
            .run(&["init", "--quiet", "--bare", "--template=", "."])
            .await?;
        let head = mirror
            .run(&["ls-remote", "--symref", &mirror.upstream, "HEAD"])
            .await?;
        mirror.default_ref = head
            .strip_prefix("ref: ")
            .and_then(|rest| rest.split_whitespace().next())
            .ok_or_else(|| io::Error::other("no default branch"))?
            .to_owned();
        mirror
            .run(&["symbolic-ref", "HEAD", &mirror.default_ref])
            .await?;
        for (name, value) in [
            ("http.receivepack", "true"),
            ("receive.fsckObjects", "true"),
            ("receive.autogc", "false"),
            ("uploadpack.allowReachableSHA1InWant", "true"),
        ] {
            mirror.run(&["config", name, value]).await?;
        }
        let (size, limit) = PUSH_BYTES.split_once('=').unwrap_or_default();
        mirror.run(&["config", size, limit]).await?;
        let hooks = mirror.root.join("hooks");
        tokio::fs::create_dir_all(&hooks).await?;
        let hook = hooks.join("pre-receive");
        tokio::fs::write(&hook, HOOK).await?;
        tokio::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .await?;
        mirror.update().await?;
        Ok(mirror)
    }

    fn git(&self) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true);
        if let Some(auth) = &self.auth {
            command
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraHeader")
                .env("GIT_CONFIG_VALUE_0", auth.as_str());
        }
        command
    }

    async fn run(&self, args: &[&str]) -> io::Result<String> {
        let out = self.git().args(args).output().await?;
        if !out.status.success() {
            return Err(io::Error::other("git failed"));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    async fn update(&self) -> io::Result<()> {
        let _one = self.refresh.lock().await;
        self.run(&[
            "fetch",
            "--quiet",
            "--prune",
            "--no-tags",
            &self.upstream,
            "+refs/heads/*:refs/heads/*",
        ])
        .await?;
        Ok(())
    }

    pub fn router(self) -> axum::Router {
        axum::Router::new()
            .fallback(handle)
            .with_state(Arc::new(self))
    }

    async fn serve(&self, request: Request) -> io::Result<Response> {
        let path = request.uri().path();
        let Some(service) = path
            .strip_prefix(&format!("/{}.git", self.repository))
            .filter(|rest| {
                matches!(
                    *rest,
                    "/info/refs" | "/git-upload-pack" | "/git-receive-pack"
                )
            })
        else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        if service == "/info/refs" {
            self.update().await?;
        }
        let post = request.method() == Method::POST;
        let mut command = self.git();
        command
            .arg("http-backend")
            .env("GIT_PROJECT_ROOT", &self.root)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("PATH_INFO", service)
            .env("QUERY_STRING", request.uri().query().unwrap_or_default())
            .env("REQUEST_METHOD", request.method().as_str())
            .env("REMOTE_USER", "hoot")
            .env("HOOT_UPSTREAM", &self.upstream)
            .env("HOOT_DEFAULT_REF", &self.default_ref)
            .env("HOOT_PROTECTED", protected())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (name, variable) in [
            (header::CONTENT_TYPE, "CONTENT_TYPE"),
            (header::CONTENT_LENGTH, "CONTENT_LENGTH"),
            (header::CONTENT_ENCODING, "HTTP_CONTENT_ENCODING"),
            (HeaderName::from_static("git-protocol"), "GIT_PROTOCOL"),
        ] {
            if let Some(value) = request.headers().get(name).and_then(|v| v.to_str().ok()) {
                command.env(variable, value);
            }
        }
        let mut child = command.spawn()?;
        let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("no pipes"));
        };
        if post {
            let mut body = request.into_body().into_data_stream();
            tokio::spawn(async move {
                while let Some(Ok(chunk)) = body.next().await {
                    if input.write_all(&chunk).await.is_err() {
                        break;
                    }
                }
            });
        }
        let mut output = BufReader::new(output);
        let mut response = Response::builder();
        loop {
            let mut line = String::new();
            if output.read_line(&mut line).await? == 0 {
                return Err(io::Error::other("git sent no response"));
            }
            let Some((name, value)) = line.trim_end().split_once(": ") else {
                break;
            };
            if name.eq_ignore_ascii_case("Status") {
                let code = value
                    .split(' ')
                    .next()
                    .and_then(|code| code.parse::<u16>().ok());
                response = response.status(code.unwrap_or(500));
            } else if let Ok(value) = HeaderValue::from_str(value) {
                response = response.header(name, value);
            }
        }
        let chunks =
            futures_util::stream::unfold((output, child), |(mut output, mut child)| async move {
                let mut chunk = vec![0; 16384];
                match output.read(&mut chunk).await {
                    Ok(0) => {
                        let _ = child.wait().await;
                        None
                    }
                    Ok(read) => {
                        chunk.truncate(read);
                        Some((Ok(Bytes::from(chunk)), (output, child)))
                    }
                    Err(error) => Some((Err(error), (output, child))),
                }
            });
        response
            .body(Body::from_stream(chunks))
            .map_err(io::Error::other)
    }
}

async fn handle(State(mirror): State<Arc<Mirror>>, request: Request) -> Response {
    match mirror.serve(request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(event = "sandbox.git", reason = %error.kind(), "git request failed");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

#[cfg(test)]
mod tests;
