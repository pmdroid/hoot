//! Setup help for a machine in a tailnet. It reads this machine's name and
//! prints commands for the operator. It never changes Tailscale.
use serde_json::Value;
use std::{fmt::Write, process::Stdio, time::Duration};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Machine {
    pub(super) name: String,
    certificates: bool,
}

/// `None` when Tailscale is absent, signed out or doesn't answer.
pub(super) async fn detect() -> Option<Machine> {
    let status = tokio::process::Command::new("tailscale")
        .args(["status", "--json", "--peers=false"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(5), status).await;
    parse(&output.ok()?.ok()?.stdout)
}

fn parse(status: &[u8]) -> Option<Machine> {
    let status: Value = serde_json::from_slice(status).ok()?;
    let name = status["Self"]["DNSName"].as_str()?.trim_end_matches('.');
    if status["BackendState"] != "Running"
        || crate::config::origin(&format!("https://{name}")).is_err()
    {
        return None;
    }
    let certificates = status["CertDomains"]
        .as_array()
        .is_some_and(|names| names.iter().any(|n| n == name));
    Some(Machine {
        name: name.into(),
        certificates,
    })
}

impl Machine {
    /// The commands that publish Hoot on these HTTPS ports of this machine.
    pub(super) fn instructions(&self, ports: &[u16]) -> String {
        let mut out = String::new();
        if ports.is_empty() {
            return out;
        }
        if !self.certificates {
            out.push_str(
                "\nFirst turn on MagicDNS and HTTPS certificates in the Tailscale admin console, under DNS.",
            );
        }
        out.push_str("\nRun these once in another terminal before you continue:\n\n");
        for port in ports {
            let _ = writeln!(
                out,
                "  sudo tailscale serve --bg --https={port} http://127.0.0.1:3000"
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_name_of_a_connected_machine_only() {
        let status = |state: &str, name: &str| {
            let certs = json!(["hoot.tail1234.ts.net"]);
            let status = json!({"BackendState":state,"Self":{"DNSName":name},"CertDomains":certs});
            parse(status.to_string().as_bytes())
        };
        let machine = status("Running", "hoot.tail1234.ts.net.").unwrap();
        assert_eq!(machine.name, "hoot.tail1234.ts.net");
        assert!(machine.certificates);
        assert!(
            !status("Running", "b.tail1234.ts.net.")
                .unwrap()
                .certificates
        );
        for (state, name) in [
            ("Stopped", "hoot.tail1234.ts.net."),
            ("NeedsLogin", ""),
            ("Running", ""),
            ("Running", "bad name'"),
        ] {
            assert_eq!(status(state, name), None, "{state} {name}");
        }
        assert_eq!(parse(b"not json"), None);
        assert_eq!(parse(b"{}"), None);
    }

    #[test]
    fn prints_one_command_for_each_port() {
        let mut machine = Machine {
            name: "hoot.tail1234.ts.net".into(),
            certificates: true,
        };
        assert_eq!(machine.instructions(&[]), "");
        let text = machine.instructions(&[443, 8443]);
        assert_eq!(text.matches("tailscale serve --bg --https=").count(), 2);
        assert!(text.contains("--https=8443 http://127.0.0.1:3000\n"));
        assert!(!text.contains("admin console"));
        machine.certificates = false;
        assert!(machine.instructions(&[443]).contains("HTTPS certificates"));
    }
}
