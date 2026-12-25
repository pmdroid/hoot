//! A minimal QEMU Machine Protocol client with a fixed set of commands.
//!
//! The QMP socket lives in the guest's private runtime directory and no guest
//! device connects to it. The host may only ask for the commands below; there
//! is no way to send an arbitrary command. Replies are bounded and read with
//! a deadline, and asynchronous events are skipped.
use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

/// The longest reply line accepted from QEMU.
const MAX_LINE: usize = 64 * 1024;
/// Events skipped while waiting for one reply.
const MAX_EVENTS: usize = 64;
const DEADLINE: Duration = Duration::from_secs(5);

/// The commands the host may send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Capabilities,
    QueryStatus,
    QueryVersion,
    Quit,
}

impl Command {
    fn name(self) -> &'static str {
        match self {
            Self::Capabilities => "qmp_capabilities",
            Self::QueryStatus => "query-status",
            Self::QueryVersion => "query-version",
            Self::Quit => "quit",
        }
    }
}

pub struct Qmp {
    stream: BufReader<UnixStream>,
}

impl Qmp {
    /// Connects, reads the greeting and leaves capabilities negotiation mode.
    pub async fn connect(socket: &Path) -> Result<Self> {
        let stream = tokio::time::timeout(DEADLINE, UnixStream::connect(socket))
            .await
            .context("QMP connection timed out")??;
        let mut qmp = Self {
            stream: BufReader::new(stream),
        };
        let greeting = qmp.line().await?;
        ensure!(greeting.get("QMP").is_some(), "unexpected QMP greeting");
        qmp.execute(Command::Capabilities).await?;
        Ok(qmp)
    }

    /// The guest's run state, such as `running`.
    pub async fn status(&mut self) -> Result<String> {
        let reply = self.execute(Command::QueryStatus).await?;
        reply["status"]
            .as_str()
            .map(str::to_owned)
            .context("query-status reply has no status")
    }

    /// QEMU's version as `major.minor.micro` with its package string.
    pub async fn version(&mut self) -> Result<String> {
        let reply = self.execute(Command::QueryVersion).await?;
        let q = &reply["qemu"];
        Ok(format!(
            "{}.{}.{} {}",
            q["major"],
            q["minor"],
            q["micro"],
            reply["package"].as_str().unwrap_or("").trim()
        ))
    }

    /// Ends QEMU at once. The guest gets no chance to shut down.
    pub async fn quit(&mut self) -> Result<()> {
        // QEMU may close the socket before or after acknowledging.
        match self.execute(Command::Quit).await {
            Ok(_) => Ok(()),
            Err(error) if error.to_string().contains("closed") => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn execute(&mut self, command: Command) -> Result<Value> {
        let mut request = json!({ "execute": command.name() }).to_string();
        request.push('\n');
        tokio::time::timeout(
            DEADLINE,
            self.stream.get_mut().write_all(request.as_bytes()),
        )
        .await
        .context("QMP write timed out")??;
        for _ in 0..MAX_EVENTS {
            let reply = self.line().await?;
            if reply.get("event").is_some() {
                continue;
            }
            if let Some(value) = reply.get("return") {
                return Ok(value.clone());
            }
            if let Some(error) = reply.get("error") {
                bail!(
                    "QMP {} failed: {}",
                    command.name(),
                    error["class"].as_str().unwrap_or("unknown error")
                );
            }
            bail!("unexpected QMP reply");
        }
        bail!("too many QMP events before the reply")
    }

    async fn line(&mut self) -> Result<Value> {
        let mut buf = Vec::new();
        let read = async {
            loop {
                let available = self.stream.fill_buf().await?;
                if available.is_empty() {
                    bail!("QMP connection closed");
                }
                let (chunk, done) = match available.iter().position(|&b| b == b'\n') {
                    Some(end) => (&available[..=end], true),
                    None => (available, false),
                };
                ensure!(buf.len() + chunk.len() <= MAX_LINE, "QMP reply too long");
                buf.extend_from_slice(chunk);
                let used = chunk.len();
                self.stream.consume(used);
                if done {
                    return Ok(());
                }
            }
        };
        tokio::time::timeout(DEADLINE, read)
            .await
            .context("QMP reply timed out")??;
        serde_json::from_slice(&buf).context("malformed QMP reply")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    async fn fake(
        replies: Vec<&'static str>,
    ) -> (std::path::PathBuf, tokio::task::JoinHandle<Vec<String>>) {
        let path = std::env::temp_dir().join(format!("qmp-{}.sock", uuid::Uuid::new_v4()));
        let listener = UnixListener::bind(&path).unwrap();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            let mut seen = Vec::new();
            write
                .write_all(b"{\"QMP\":{\"version\":{},\"capabilities\":[]}}\n")
                .await
                .unwrap();
            for reply in replies {
                let Ok(Some(line)) = lines.next_line().await else {
                    break;
                };
                seen.push(line);
                write.write_all(reply.as_bytes()).await.unwrap();
            }
            seen
        });
        (path, task)
    }

    #[tokio::test]
    async fn sends_only_fixed_commands_and_skips_events() {
        let (path, task) = fake(vec![
            "{\"return\":{}}\n",
            "{\"event\":\"RESUME\"}\n{\"return\":{\"status\":\"running\",\"running\":true}}\n",
            "{\"return\":{}}\n",
        ])
        .await;
        let mut qmp = Qmp::connect(&path).await.unwrap();
        assert_eq!(qmp.status().await.unwrap(), "running");
        qmp.quit().await.unwrap();
        let seen = task.await.unwrap();
        assert_eq!(
            seen,
            [
                "{\"execute\":\"qmp_capabilities\"}",
                "{\"execute\":\"query-status\"}",
                "{\"execute\":\"quit\"}"
            ]
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn rejects_oversized_and_malformed_replies() {
        let long: &'static str =
            Box::leak(format!("{{\"return\":\"{}\"}}\n", "x".repeat(MAX_LINE)).into_boxed_str());
        let (path, _task) = fake(vec!["{\"return\":{}}\n", long]).await;
        let mut qmp = Qmp::connect(&path).await.unwrap();
        assert!(
            qmp.status()
                .await
                .unwrap_err()
                .to_string()
                .contains("too long")
        );
        let _ = std::fs::remove_file(path);

        let (path, _task) = fake(vec!["not json\n"]).await;
        assert!(Qmp::connect(&path).await.is_err());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn error_replies_name_only_the_class() {
        let (path, _task) = fake(vec![
            "{\"return\":{}}\n",
            "{\"error\":{\"class\":\"GenericError\",\"desc\":\"guest text\"}}\n",
        ])
        .await;
        let mut qmp = Qmp::connect(&path).await.unwrap();
        let error = qmp.version().await.unwrap_err().to_string();
        assert!(error.contains("GenericError") && !error.contains("guest text"));
        let _ = std::fs::remove_file(path);
    }
}
