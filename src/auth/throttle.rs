//! Bounds the sign-in work a caller without a session can start. Everything
//! here is in memory and runs before the database or Slack is contacted.
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
    sync::Mutex,
    time::{Duration, Instant},
};

/// A fixed-window counter per client with a cap across all clients.
///
/// Every count is dropped when the window turns over, and a client is only
/// remembered once a request of its own was admitted, so the map never holds
/// more than `total` entries.
pub(crate) struct Limiter {
    each: u32,
    total: u32,
    window: Duration,
    state: Mutex<State>,
}

struct State {
    started: Instant,
    admitted: u32,
    clients: HashMap<IpAddr, u32>,
}

impl Limiter {
    pub(crate) fn new(each: u32, total: u32, window: Duration) -> Self {
        Self {
            each,
            total,
            window,
            state: Mutex::new(State {
                started: Instant::now(),
                admitted: 0,
                clients: HashMap::new(),
            }),
        }
    }

    /// Counts one request and says whether it may proceed. A request without
    /// a client is held to the overall cap alone.
    fn admit_at(&self, client: Option<IpAddr>, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if now.saturating_duration_since(state.started) >= self.window {
            state.started = now;
            state.admitted = 0;
            state.clients.clear();
        }
        if state.admitted >= self.total {
            return false;
        }
        if let Some(client) = client {
            let count = state.clients.entry(client).or_insert(0);
            if *count >= self.each {
                return false;
            }
            *count += 1;
        }
        state.admitted += 1;
        true
    }

    #[cfg(test)]
    fn remembered(&self) -> usize {
        self.state.lock().unwrap().clients.len()
    }
}

/// The limiter key for a connection's peer address.
///
/// A loopback peer is the HTTPS proxy on the same host, not a client, so it
/// gets no key and only the overall cap applies. Forwarding headers are not
/// read: any caller can set them. IPv6 clients are counted by /64, the
/// smallest block a network normally hands to one site.
fn client(peer: IpAddr) -> Option<IpAddr> {
    match peer.to_canonical() {
        ip if ip.is_loopback() => None,
        IpAddr::V6(ip) => Some(IpAddr::V6(Ipv6Addr::from(
            u128::from(ip) & !u128::from(u64::MAX),
        ))),
        ip => Some(ip),
    }
}

/// Limits for the Slack sign-in entry points, shared by every request.
pub(crate) struct SignIn {
    requests: Limiter,
    denials: Limiter,
}

impl Default for SignIn {
    fn default() -> Self {
        Self {
            // A complete sign-in is two requests: the start and the return.
            requests: Limiter::new(30, 300, Duration::from_secs(60)),
            denials: Limiter::new(30, 30, Duration::from_secs(3600)),
        }
    }
}

impl SignIn {
    /// Whether a sign-in request from this peer may reach the database.
    pub(crate) fn admit(&self, peer: Option<IpAddr>) -> bool {
        self.requests
            .admit_at(peer.and_then(client), Instant::now())
    }

    /// Whether one more refused sign-in may be written to the audit trail.
    pub(crate) fn record_denial(&self) -> bool {
        self.denials.admit_at(None, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn v4(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, last)))
    }

    #[test]
    fn each_client_has_its_own_allowance() {
        let limiter = Limiter::new(2, 100, Duration::from_secs(60));
        let now = Instant::now();
        assert!(limiter.admit_at(v4(1), now));
        assert!(limiter.admit_at(v4(1), now));
        assert!(!limiter.admit_at(v4(1), now));
        assert!(!limiter.admit_at(v4(1), now + Duration::from_secs(59)));
        // Another client is unaffected.
        assert!(limiter.admit_at(v4(2), now));
    }

    #[test]
    fn the_overall_cap_holds_across_clients_and_without_one() {
        let limiter = Limiter::new(2, 5, Duration::from_secs(60));
        let now = Instant::now();
        for last in 1..=2 {
            assert!(limiter.admit_at(v4(last), now));
            assert!(limiter.admit_at(v4(last), now));
        }
        // Requests without a client count toward the cap and nothing else.
        assert!(limiter.admit_at(None, now));
        assert!(!limiter.admit_at(None, now));
        assert!(!limiter.admit_at(v4(3), now));
        // A refused request neither counts nor is remembered.
        assert_eq!(limiter.remembered(), 2);

        let alone = Limiter::new(1, 3, Duration::from_secs(60));
        assert!((0..3).all(|_| alone.admit_at(None, now)));
        assert!(!alone.admit_at(None, now));
    }

    #[test]
    fn a_new_window_starts_every_count_again() {
        let limiter = Limiter::new(1, 2, Duration::from_secs(60));
        let now = Instant::now();
        assert!(limiter.admit_at(v4(1), now));
        assert!(limiter.admit_at(v4(2), now));
        assert!(!limiter.admit_at(v4(1), now + Duration::from_secs(59)));
        assert!(!limiter.admit_at(v4(3), now + Duration::from_secs(59)));
        let later = now + Duration::from_secs(60);
        assert!(limiter.admit_at(v4(3), later));
        assert!(limiter.admit_at(v4(1), later));
        assert!(!limiter.admit_at(v4(2), later));
        // An earlier reading of the clock cannot reopen or extend the window.
        assert!(!limiter.admit_at(v4(2), now));
    }

    #[test]
    fn memory_stays_within_the_overall_cap() {
        let limiter = Limiter::new(1, 8, Duration::from_secs(60));
        let now = Instant::now();
        let address = |n: u32| Some(IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + n)));
        for n in 0..1000 {
            assert_eq!(limiter.admit_at(address(n), now), n < 8);
        }
        assert_eq!(limiter.remembered(), 8);
        // The turn of the window forgets every client seen before it.
        assert!(limiter.admit_at(address(2000), now + Duration::from_secs(61)));
        assert_eq!(limiter.remembered(), 1);
    }

    #[test]
    fn keys_follow_the_peer_not_a_header() {
        let v6 = |text: &str| client(text.parse().unwrap());
        assert_eq!(client("203.0.113.9".parse().unwrap()), v4(9));
        // A local proxy is not a client.
        assert_eq!(client("127.0.0.1".parse().unwrap()), None);
        assert_eq!(v6("::1"), None);
        assert_eq!(v6("::ffff:127.0.0.1"), None);
        // An IPv4 peer on a dual-stack socket is the same client.
        assert_eq!(v6("::ffff:203.0.113.9"), v4(9));
        // One /64 is one client; the next /64 is another.
        assert_eq!(v6("2001:db8:1:2:aaaa::1"), v6("2001:db8:1:2:bbbb::2"));
        assert_eq!(v6("2001:db8:1:2:aaaa::1"), v6("2001:db8:1:2::"));
        assert_ne!(v6("2001:db8:1:2::1"), v6("2001:db8:1:3::1"));
    }

    #[test]
    fn sign_in_limits_requests_per_client_and_denial_records_overall() {
        let sign_in = SignIn::default();
        assert!((0..30).all(|_| sign_in.admit(v4(1))));
        assert!(!sign_in.admit(v4(1)));
        assert!(sign_in.admit(v4(2)));
        // Behind a local proxy only the overall cap applies.
        let proxy = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!((0..269).all(|_| sign_in.admit(proxy)));
        assert!(!sign_in.admit(proxy));
        assert!(!sign_in.admit(v4(3)));

        assert!((0..30).all(|_| sign_in.record_denial()));
        assert!(!sign_in.record_denial());
    }
}
