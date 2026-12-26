//! One HTTPS port per preview on the machine's Tailscale name. The operator
//! runs `tailscale serve` once for each port. Hoot never calls Tailscale.
//!
//! Ports are separate browser origins but share cookies and one site, so the
//! grant's login adds a cookie name for each port and an opening link that
//! names its preview.
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};

/// `tailscale serve` marks requests that came from the public internet and
/// removes the header from everything else.
pub(super) const FUNNEL: &str = "tailscale-funnel-request";
const PORTS: &str = "8443,8444,8445,8446";
const MAX_PORTS: usize = 16;

pub(super) struct Tailnet {
    host: String,
    ports: BTreeSet<u16>,
    free: Arc<Mutex<VecDeque<u16>>>,
    pub(super) shares_dashboard: bool,
}

/// A port held by one preview. The queue returns the port that has been free
/// the longest, which keeps a new app away from a recent one's open tabs.
pub(super) struct Slot {
    pub(super) port: u16,
    free: Arc<Mutex<VecDeque<u16>>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.free.lock().unwrap().push_back(self.port);
    }
}

impl Tailnet {
    /// The name defaults to the dashboard's when that is a Tailscale name.
    pub(super) fn new(dashboard: &str, host: Option<&str>, ports: Option<&str>) -> Result<Self> {
        let url = url::Url::parse(dashboard)?;
        let host = host.or(url.domain()).unwrap_or_default();
        ensure!(
            url.scheme() == "https"
                && host.len() <= 253
                && host.strip_suffix(".ts.net").is_some_and(|name| {
                    name.split('.').count() == 2
                        && name.split('.').all(|label| {
                            !label.is_empty()
                                && label.len() <= 63
                                && !label.starts_with('-')
                                && !label.ends_with('-')
                                && label.bytes().all(|b| {
                                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
                                })
                        })
                }),
            "Set HOOT_PREVIEW_HOST to this machine's Tailscale name, for example hoot.tail1234.ts.net"
        );
        let shares_dashboard = url.domain() == Some(host);
        let list = ports
            .unwrap_or(PORTS)
            .split(',')
            .map(|port| port.trim().parse::<u16>())
            .collect::<Result<Vec<_>, _>>()
            .ok();
        let ports: BTreeSet<u16> = list.iter().flatten().copied().collect();
        ensure!(
            list.is_some_and(|list| list.len() == ports.len())
                && (1..=MAX_PORTS).contains(&ports.len())
                && ports.iter().all(|port| *port >= 1024)
                && !(shares_dashboard
                    && url
                        .port_or_known_default()
                        .is_some_and(|p| ports.contains(&p))),
            "Set HOOT_PREVIEW_PORTS to 1 to 16 different ports from 1024 up that the dashboard does not use, for example {PORTS}"
        );
        Ok(Self {
            host: host.into(),
            free: Arc::new(Mutex::new(ports.iter().copied().collect())),
            ports,
            shares_dashboard,
        })
    }

    pub(super) fn ports(&self) -> Vec<u16> {
        self.ports.iter().copied().collect()
    }

    pub(super) fn take(&self) -> Option<Slot> {
        let port = self.free.lock().unwrap().pop_front()?;
        Some(Slot {
            port,
            free: self.free.clone(),
        })
    }

    pub(super) fn full(&self) -> bool {
        self.free.lock().unwrap().is_empty()
    }

    pub(super) fn origin(&self, slot: &Slot) -> String {
        format!("https://{}:{}", self.host, slot.port)
    }

    /// The configured port that an exact request authority names.
    pub(super) fn port(&self, authority: &str) -> Option<u16> {
        let digits = authority.strip_prefix(&self.host)?.strip_prefix(':')?;
        let port = digits.parse().ok()?;
        (self.ports.contains(&port) && port.to_string() == digits).then_some(port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HOST: &str = "hoot.tail1234.ts.net";

    #[test]
    fn accepts_one_machine_name_and_distinct_ports() {
        let shared = format!("https://{HOST}");
        let tailnet = Tailnet::new(&shared, None, None).unwrap();
        assert!(tailnet.shares_dashboard);
        assert_eq!(tailnet.ports, BTreeSet::from([8443, 8444, 8445, 8446]));
        let public = "https://hoot.example.com";
        assert!(
            !Tailnet::new(public, Some(HOST), Some("9000, 9001"))
                .unwrap()
                .shares_dashboard
        );
        for (dashboard, host) in [
            (public, None),
            (public, Some("tail1234.ts.net")),
            (public, Some("a.hoot.tail1234.ts.net")),
            (public, Some("hoot.tail1234.ts.net.example.com")),
            (public, Some("*.tail1234.ts.net")),
            (public, Some("hoot.tail1234.ts.net:8443")),
            (public, Some("Hoot.tail1234.ts.net")),
            ("http://hoot.example.com", Some(HOST)),
        ] {
            assert!(Tailnet::new(dashboard, host, None).is_err(), "{host:?}");
        }
        for ports in ["", "443", "8443,8443", "8443;8444", "70000", "8443,"] {
            assert!(Tailnet::new(public, Some(HOST), Some(ports)).is_err());
        }
        let many = (9000..9017).map(|p| p.to_string()).collect::<Vec<_>>();
        assert!(Tailnet::new(public, Some(HOST), Some(&many.join(","))).is_err());
        assert!(Tailnet::new(&format!("{shared}:8443"), None, None).is_err());
        assert!(Tailnet::new(&format!("{shared}:9443"), None, None).is_ok());
    }

    #[test]
    fn reuses_the_port_that_was_free_longest() {
        let tailnet =
            Tailnet::new("https://a.example", Some(HOST), Some("9000,9001,9002")).unwrap();
        let first = tailnet.take().unwrap();
        assert_eq!(tailnet.origin(&first), format!("https://{HOST}:9000"));
        drop(first);
        let held = [(); 3].map(|()| tailnet.take().unwrap());
        assert_eq!(held.each_ref().map(|slot| slot.port), [9001, 9002, 9000]);
        assert!(tailnet.full() && tailnet.take().is_none());
        drop(held);
        assert!(!tailnet.full());
    }

    #[test]
    fn matches_only_its_own_authorities() {
        let tailnet = Tailnet::new("https://a.example", Some(HOST), None).unwrap();
        assert_eq!(tailnet.port(&format!("{HOST}:8444")), Some(8444));
        for authority in [
            HOST,
            "hoot.tail1234.ts.net:9999",
            "hoot.tail1234.ts.net:08444",
            "hoot.tail1234.ts.net:+8444",
            "hoot.tail1234.ts.net.:8444",
            "other.tail1234.ts.net:8444",
            "hoot.tail1234.ts.net.example.com:8444",
        ] {
            assert_eq!(tailnet.port(authority), None, "{authority}");
        }
    }
}
