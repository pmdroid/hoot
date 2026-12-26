//! Pin a loopback listener to the process group of a running command.
use super::Daemon;
use hoot_sandbox_protocol::preview;
use std::{fs, io, net::Ipv4Addr, sync::atomic::Ordering};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    task::JoinSet,
};

fn listener(port: u16, uid: u32, pgid: i32) -> Option<u64> {
    if pgid <= 0 {
        return None;
    }
    let tcp = fs::read_to_string("/proc/net/tcp").ok()?;
    let address = format!("0100007F:{port:04X}");
    let mut matching = tcp.lines().filter_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        (fields.len() > 9 && fields[1] == address && fields[3] == "0A").then_some(fields)
    });
    let row = matching.next()?;
    if matching.next().is_some() || row[7].parse::<u32>().ok()? != uid {
        return None;
    }
    let inode = row[9].parse().ok()?;
    let socket = format!("socket:[{inode}]");
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        if !entry
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            continue;
        }
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let group = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(2)?
            .parse::<i32>()
            .ok()?;
        if group != pgid {
            continue;
        }
        let Ok(mut fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        if fds.any(|fd| {
            fd.ok()
                .and_then(|fd| fs::read_link(fd.path()).ok())
                .is_some_and(|link| link.as_os_str() == socket.as_str())
        }) {
            return Some(inode);
        }
    }
    None
}

impl Daemon {
    pub async fn serve_preview(
        &self,
        mut io: impl AsyncRead + AsyncWrite + Unpin,
    ) -> io::Result<()> {
        let (op, port) = preview::registration(&mut io).await?;
        let denied = io::ErrorKind::PermissionDenied;
        let (uid, _) = self.config.run_as.ok_or(denied)?;
        let command = self
            .registry
            .lock()
            .unwrap()
            .ops
            .get(&op)
            .cloned()
            .ok_or(denied)?;
        let pgid = command.pgid.load(Ordering::Acquire);
        let inode = listener(port, uid, pgid).ok_or(denied)?;
        let current = || !command.is_finished() && listener(port, uid, pgid) == Some(inode);
        let addr = (Ipv4Addr::LOCALHOST, port);
        drop(TcpStream::connect(addr).await?);
        if !current() || command.preview.send_replace(true) {
            return Err(denied.into());
        }
        // Registration succeeded. Leave just this service running.
        for other in self.registry.lock().unwrap().ops.values() {
            if other.op != op && !other.is_finished() {
                other.cancel();
            }
        }
        let mut streams = JoinSet::new();
        preview::serve(io, current, |mut stream| {
            while streams.try_join_next().is_some() {}
            if streams.len() >= preview::LIMIT {
                return false;
            }
            streams.spawn(async move {
                if let Ok(mut tcp) = TcpStream::connect(addr).await
                    && listener(port, uid, pgid) == Some(inode)
                {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                }
            });
            true
        })
        .await
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{DaemonConfig, operation::Operation};
    use hoot_sandbox_protocol::{CommandSpec, OperationId};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn only_the_registered_group_can_serve_the_pinned_loopback_port() {
        // Use this process's uid and gid, without changing privilege.
        use std::os::unix::fs::MetadataExt;
        let me = fs::metadata("/proc/self").unwrap();
        let daemon = Daemon::new(DaemonConfig {
            workspace: std::env::temp_dir(),
            run_as: Some((me.uid(), me.gid())),
            ..Default::default()
        });
        let op = OperationId::new("web").unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let command = CommandSpec {
            argv: vec![
                "python3".into(),
                "-B".into(),
                "-m".into(),
                "http.server".into(),
                "--bind".into(),
                "127.0.0.1".into(),
                port.to_string(),
            ],
            timeout_ms: 15000,
            output_limit: 4096,
            cwd: None,
            env: vec![],
        };
        let server = Operation::start(op.clone(), [0; 32], command, &daemon.config);
        daemon
            .registry
            .lock()
            .unwrap()
            .ops
            .insert(op.clone(), server.clone());
        tokio::time::timeout(Duration::from_secs(5), async {
            while listener(port, me.uid(), server.pgid.load(Ordering::Acquire)).is_none() {
                assert!(!server.is_finished());
                tokio::time::sleep(Duration::from_millis(30)).await
            }
        })
        .await
        .unwrap();
        assert!(listener(port, me.uid(), i32::MAX).is_none());
        let (host, guest) = tokio::io::duplex(65536);
        let task = tokio::spawn(async move { daemon.serve_preview(guest).await });
        let link = preview::Link::connect(host, &op, port).await.unwrap();
        let get = || async {
            let mut stream = link.open().await.unwrap();
            stream
                .write_all(b"GET /does-not-exist-hoot HTTP/1.0\r\n\r\n")
                .await
                .unwrap();
            let mut response = [0; 12];
            stream.read_exact(&mut response).await.unwrap();
            assert_eq!(&response, b"HTTP/1.0 404");
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(get(), get());
        })
        .await
        .unwrap();
        server.cancel();
        tokio::time::timeout(Duration::from_secs(4), link.closed())
            .await
            .unwrap();
        task.await.unwrap().unwrap();
    }
}
