use super::{lease::Binding, policy, repository::Repository};
use crate::{App, channels, egress};
use futures_util::{StreamExt, stream::FuturesUnordered};
use hoot_sandbox_protocol::outbound::{self, LIMIT, PROXY, Stream};
use std::{
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UnixStream},
    task::JoinSet,
    time::{Instant, timeout},
};
use url::Url;

const SETUP: Duration = Duration::from_secs(15);
const IDLE: Duration = Duration::from_secs(60);
const RECHECK: Duration = Duration::from_secs(2);
pub(super) const JOB_BYTES: u64 = 4 << 30;
const HEADER: usize = 8192;

pub(super) struct Grant {
    app: App,
    binding: Binding,
    revision: i64,
    repository: Option<Arc<Repository>>,
    remaining: Arc<AtomicU64>,
    git: Option<axum::Router>,
}

impl Grant {
    pub fn new(
        app: App,
        binding: Binding,
        revision: i64,
        repository: Option<Arc<Repository>>,
        remaining: Arc<AtomicU64>,
        git: Option<axum::Router>,
    ) -> Self {
        Self {
            app,
            binding,
            revision,
            repository,
            remaining,
            git,
        }
    }

    async fn allowed(&self, origin: &str, audit: bool) -> bool {
        let b = &self.binding;
        if b.cancelled.load(Ordering::Acquire) || self.remaining.load(Ordering::Relaxed) == 0 {
            return false;
        }
        let request = b.request(policy::Action::Fetch, 0);
        let decision = if audit {
            policy::check_for(&self.app, b.lessee, &request).await
        } else {
            policy::peek_for(&self.app, b.lessee, &request).await
        };
        if !decision.allowed
            || !policy::outbound_enabled(&self.app, &b.channel, self.revision)
                .await
                .unwrap_or(false)
        {
            return false;
        }
        if let Some(repo) = &self.repository
            && repo.check().await.is_err()
        {
            return false;
        }
        channels::network_allowed(&self.app, &b.team_id, b.generation, &b.channel, origin)
            .await
            .unwrap_or(false)
    }

    pub async fn connect(
        self,
        path: PathBuf,
        deadline: Instant,
        tasks: &mut JoinSet<()>,
        env: &mut Vec<(String, String)>,
    ) -> bool {
        let Ok(mut socket) = UnixStream::connect(path).await else {
            return false;
        };
        if outbound::handshake(&mut socket).await.is_err() {
            return false;
        }
        let has_git = self.git.is_some();
        tasks.spawn(async move {
            let (send, mut incoming) = tokio::sync::mpsc::channel(LIMIT);
            let remaining = self.remaining.clone();
            let serve = outbound::serve_ready(socket, move |stream| {
                if send.try_send(stream).is_err() {
                    dropped("tunnel_limit", &remaining);
                }
            });
            tokio::pin!(serve);
            let mut active = FuturesUnordered::new();
            loop {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(deadline) => break,
                    _ = &mut serve => {
                        dropped("proxy_closed", &self.remaining);
                        break;
                    }
                    _ = active.next(), if !active.is_empty() => {},
                    Some(stream) = incoming.recv(), if active.len() < LIMIT => {
                        active.push(self.tunnel(stream));
                    }
                }
            }
        });
        for name in ["https_proxy", "HTTPS_PROXY"] {
            env.push((name.into(), PROXY.into()));
        }
        for name in ["no_proxy", "NO_PROXY"] {
            env.push((name.into(), "localhost,127.0.0.1,::1".into()));
        }
        if has_git {
            env.extend(super::git::guest_env());
        }
        true
    }

    async fn serve_git(&self, router: axum::Router, first: &[u8], stream: &mut Stream) {
        if !self.allowed(super::git::ORIGIN, true).await {
            dropped("access_denied", &self.remaining);
            return;
        }
        let (mut near, far) = tokio::io::duplex(65536);
        let server = hyper::server::conn::http1::Builder::new().serve_connection(
            hyper_util::rt::TokioIo::new(far),
            hyper_util::service::TowerToHyperService::new(router),
        );
        let guard = async {
            while let Ok(true) = timeout(RECHECK, self.allowed(super::git::ORIGIN, false)).await {
                tokio::time::sleep(RECHECK).await;
            }
        };
        let forward = async {
            let relayed = async move {
                charge(&self.remaining, first.len())?;
                near.write_all(first).await?;
                relay(stream, &mut near, &self.remaining).await
            };
            tokio::join!(relayed, server).0
        };
        tokio::select! {
            biased;
            () = guard => dropped("access_revoked", &self.remaining),
            done = forward => {
                if let Err(error) = done {
                    dropped(cause(&error), &self.remaining);
                }
            }
        }
    }

    async fn upstream(
        &self,
        stream: &mut (impl AsyncRead + Unpin),
    ) -> Result<(Url, TcpStream), &'static str> {
        let url = target(stream).await.ok_or("bad_request")?;
        if self.remaining.load(Ordering::Relaxed) == 0 {
            return Err("download_limit");
        }
        let origin = url.origin().ascii_serialization();
        if !self.allowed(&origin, true).await {
            return Err("access_denied");
        }
        let addresses = destinations(&url).await.ok_or("unresolved_host")?;
        if !self.allowed(&origin, false).await {
            return Err("access_denied");
        }
        let upstream = TcpStream::connect(addresses.as_slice())
            .await
            .map_err(|_| "connect_failed")?;
        Ok((url, upstream))
    }

    async fn tunnel(&self, mut stream: Stream) {
        let mut first = [0; 5];
        if !matches!(
            timeout(SETUP, stream.read_exact(&mut first)).await,
            Ok(Ok(_))
        ) {
            dropped("bad_request", &self.remaining);
            return;
        }
        if &first != b"CONNE"
            && let Some(router) = self.git.clone()
        {
            self.serve_git(router, &first, &mut stream).await;
            return;
        }
        let mut request = (&first[..]).chain(&mut stream);
        let connected = timeout(SETUP, self.upstream(&mut request))
            .await
            .unwrap_or(Err("setup_timeout"));
        let Ok((url, mut remote)) = connected.map_err(|reason| dropped(reason, &self.remaining))
        else {
            let refusal: &[u8] = if self.remaining.load(Ordering::Relaxed) == 0 {
                b"HTTP/1.1 403 Sandbox download limit reached\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n"
            };
            let _ = timeout(RECHECK, stream.write_all(refusal)).await;
            return;
        };
        let origin = url.origin().ascii_serialization();
        let guard = async {
            while let Ok(true) = timeout(RECHECK, self.allowed(&origin, false)).await {
                tokio::time::sleep(RECHECK).await;
            }
        };
        let forward = async {
            timeout(SETUP, async {
                stream
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await?;
                let first = client_hello(&mut stream, &url).await?;
                charge(&self.remaining, first.len())?;
                remote.write_all(&first).await
            })
            .await??;
            relay(&mut stream, &mut remote, &self.remaining).await
        };
        tokio::select! {
            biased;
            () = guard => dropped("access_revoked", &self.remaining),
            done = forward => {
                if let Err(error) = done {
                    dropped(cause(&error), &self.remaining);
                }
            }
        }
    }
}

fn cause(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::TimedOut => "setup_timeout",
        io::ErrorKind::PermissionDenied => "tls_name_mismatch",
        io::ErrorKind::InvalidData => "not_tls",
        _ => "connection_broken",
    }
}

fn dropped(reason: &'static str, remaining: &AtomicU64) {
    let left = remaining.load(Ordering::Relaxed);
    if left > 0 {
        warn(reason, left);
    }
}

fn warn(reason: &'static str, bytes_left: u64) {
    tracing::warn!(
        event = "sandbox.tunnel",
        reason,
        bytes_left,
        "dropped a sandbox connection"
    );
}

async fn target(reader: &mut (impl AsyncRead + Unpin)) -> Option<Url> {
    let mut buf = [0; HEADER];
    let mut len = 0;
    loop {
        let n = reader.read(&mut buf[len..]).await.ok()?;
        if n == 0 {
            return None;
        }
        len += n;
        if buf[..len].ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    if req.parse(&buf[..len]).ok()? != httparse::Status::Complete(len)
        || req.method != Some("CONNECT")
    {
        return None;
    }
    let host = req.path?.strip_suffix(":443")?;
    if host.is_empty()
        || !host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-:[]".contains(&c))
    {
        return None;
    }
    let origin = channels::canonical_network_origin(&format!("https://{host}"))?;
    if !origin.strip_prefix("https://")?.eq_ignore_ascii_case(host) {
        return None;
    }
    let url = Url::parse(&origin).ok()?;
    if url.port().is_some() {
        return None;
    }
    egress::admit(&url).ok()?;
    Some(url)
}

async fn destinations(url: &Url) -> Option<Vec<SocketAddr>> {
    let local = tokio::task::spawn_blocking(if_addrs::get_if_addrs)
        .await
        .ok()?
        .ok()?;
    let ips: Vec<_> = local.iter().map(|iface| iface.ip()).collect();
    egress::resolve_excluding(url, &ips).await.ok()
}

async fn client_hello(reader: &mut (impl AsyncRead + Unpin), url: &Url) -> io::Result<Vec<u8>> {
    let mut acceptor = rustls::server::Acceptor::default();
    let mut data = Vec::new();
    let mut buf = [0; 4096];
    while data.len() < 65536 {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        let mut chunk = &buf[..n];
        while !chunk.is_empty() {
            if acceptor.read_tls(&mut chunk)? == 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if let Some(accepted) = acceptor.accept().map_err(|_| io::ErrorKind::InvalidData)? {
                return match (url.host(), accepted.client_hello().server_name()) {
                    (Some(url::Host::Domain(name)), Some(sni))
                        if name.eq_ignore_ascii_case(sni) =>
                    {
                        Ok(data)
                    }
                    (Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)), None) => Ok(data),
                    _ => Err(io::ErrorKind::PermissionDenied.into()),
                };
            }
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

fn charge(remaining: &AtomicU64, bytes: usize) -> io::Result<()> {
    remaining
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            n.checked_sub(bytes as u64)
        })
        .map(|_| ())
        .map_err(|_| {
            if remaining.swap(0, Ordering::Relaxed) > 0 {
                warn("download_limit", 0);
            }
            io::ErrorKind::QuotaExceeded.into()
        })
}

async fn relay(
    a: &mut (impl AsyncRead + AsyncWrite + Unpin),
    b: &mut (impl AsyncRead + AsyncWrite + Unpin),
    remaining: &AtomicU64,
) -> io::Result<()> {
    let mut left = [0; 16384];
    let mut right = [0; 16384];
    loop {
        tokio::select! {
            read = a.read(&mut left) => {
                let n = read?;
                if n == 0 { break; }
                charge(remaining, n)?;
                timeout(IDLE,b.write_all(&left[..n])).await??;
            }
            read = b.read(&mut right) => {
                let n = read?;
                if n == 0 { break; }
                charge(remaining, n)?;
                timeout(IDLE,a.write_all(&right[..n])).await??;
            }
            _ = tokio::time::sleep(IDLE) => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
