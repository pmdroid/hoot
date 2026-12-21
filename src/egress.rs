//! The one way out for calls whose destination is chosen by a plugin, an
//! admin or a provider response. Such a destination must be a public address.
//!
//! - [`public_address`] is the single definition of "public".
//! - [`admit`] refuses a URL whose host is a non-public address or a local name.
//! - [`Client`] resolves a hostname once per connection, refuses the whole
//!   answer unless every address is public, and connects only to the checked
//!   addresses. It follows no redirects and uses no proxy.
//! - [`resolve`] gives the same checked answer to code that builds one
//!   client per connection and pins it with `resolve_to_addrs`.
//!
//! Hoot's own fixed providers keep the app-wide client.
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use url::{Host, Url};

/// A name with more addresses than this is connected through its first ones.
const MAX_RESOLVED_ADDRESSES: usize = 16;

/// The destination is not a public address. Carries no detail on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("destination is not a public address")
    }
}

impl std::error::Error for Refused {}

/// Whether a failed send was stopped here before anything left the host.
pub(crate) fn refused(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        if error.is::<Refused>() {
            return true;
        }
        next = error.source();
    }
    false
}

/// For call sites that report every transport failure with one fixed
/// message: keep that message, except when the destination was refused here.
pub(crate) fn or_generic(error: reqwest::Error, generic: &'static str) -> anyhow::Error {
    if refused(&error) {
        Refused.into()
    } else {
        anyhow::anyhow!(generic)
    }
}

pub(crate) fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let raw = u32::from(ip);
            // Exclude private, loopback, link-local, CGNAT, IETF special use,
            // documentation, benchmarking, multicast, class E and broadcast.
            ![
                (Ipv4Addr::new(0, 0, 0, 0), 8),
                (Ipv4Addr::new(10, 0, 0, 0), 8),
                (Ipv4Addr::new(100, 64, 0, 0), 10),
                (Ipv4Addr::new(127, 0, 0, 0), 8),
                (Ipv4Addr::new(169, 254, 0, 0), 16),
                (Ipv4Addr::new(172, 16, 0, 0), 12),
                (Ipv4Addr::new(192, 0, 0, 0), 24),
                (Ipv4Addr::new(192, 0, 2, 0), 24),
                (Ipv4Addr::new(192, 88, 99, 0), 24),
                (Ipv4Addr::new(192, 168, 0, 0), 16),
                (Ipv4Addr::new(198, 18, 0, 0), 15),
                (Ipv4Addr::new(198, 51, 100, 0), 24),
                (Ipv4Addr::new(203, 0, 113, 0), 24),
                (Ipv4Addr::new(224, 0, 0, 0), 3),
            ]
            .into_iter()
            .any(|(network, prefix)| raw >> (32 - prefix) == u32::from(network) >> (32 - prefix))
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            // Only ordinary global unicast. Deny IETF reserved allocations,
            // documentation and 6to4. This also excludes mapped, compatible
            // and translated IPv4, loopback, ULA and link-local prefixes.
            a & 0xe000 == 0x2000
                && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
                && a != 0x2002
                && !(a == 0x3fff && b & 0xf000 == 0)
        }
    }
}

/// A complete DNS answer is usable only when every address in it is public.
/// A mixed answer is refused whole, never filtered.
pub(crate) fn all_public(observed: &[IpAddr]) -> bool {
    !observed.is_empty() && observed.iter().copied().all(public_address)
}

// Names that only resolve inside a private network. Reserved test and
// documentation names are left to DNS, where they do not resolve.
fn local_name(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    !name.contains('.')
        || [
            "localhost",
            "localdomain",
            "local",
            "internal",
            "intranet",
            "lan",
            "home",
            "corp",
            "arpa",
            "onion",
        ]
        .iter()
        .any(|suffix| {
            name.rsplit_once('.')
                .is_some_and(|(_, last)| last.eq_ignore_ascii_case(suffix))
        })
}

/// Early check of a destination URL, before any DNS or request. A literal
/// address must be public and a hostname must not be a local name. The
/// connect-time check in [`Client`] and [`resolve`] still applies to names.
pub(crate) fn admit(url: &Url) -> Result<(), Refused> {
    let public = match url.host() {
        Some(Host::Ipv4(ip)) => public_address(ip.into()),
        Some(Host::Ipv6(ip)) => public_address(ip.into()),
        Some(Host::Domain(name)) => !local_name(name),
        None => false,
    };
    if public { Ok(()) } else { Err(Refused) }
}

/// Why [`resolve`] produced no address.
#[derive(Debug)]
pub(crate) enum Unresolved {
    /// The answer held an address that is not public.
    Refused,
    /// The name could not be looked up right now.
    Lookup,
}

/// Look the name up once and return its complete, checked answer.
async fn checked(host: &str) -> Result<Vec<IpAddr>, Unresolved> {
    #[cfg(test)]
    let observed = match fake_dns::next(host) {
        Some(fake_dns::Answer::Mock(ip)) => return Ok(vec![ip]),
        Some(fake_dns::Answer::Real(ips)) => ips,
        None => system(host).await?,
    };
    #[cfg(not(test))]
    let observed = system(host).await?;
    if observed.is_empty() {
        return Err(Unresolved::Lookup);
    }
    if !all_public(&observed) {
        return Err(Unresolved::Refused);
    }
    Ok(observed.into_iter().take(MAX_RESOLVED_ADDRESSES).collect())
}

async fn system(host: &str) -> Result<Vec<IpAddr>, Unresolved> {
    Ok(tokio::net::lookup_host((host, 0))
        .await
        .map_err(|_| Unresolved::Lookup)?
        .map(|addr| addr.ip())
        .collect())
}

/// Resolve a destination once for a client that is then pinned to the
/// returned addresses with `resolve_to_addrs`. A literal address gets the
/// same check without DNS.
pub(crate) async fn resolve(url: &Url) -> Result<Vec<SocketAddr>, Unresolved> {
    let port = url.port_or_known_default().ok_or(Unresolved::Refused)?;
    let ips = match url.host().ok_or(Unresolved::Refused)? {
        Host::Ipv4(ip) => literal(ip.into())?,
        Host::Ipv6(ip) => literal(ip.into())?,
        Host::Domain(name) if local_name(name) => return Err(Unresolved::Refused),
        Host::Domain(name) => checked(name).await?,
    };
    Ok(ips
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect())
}

fn literal(ip: IpAddr) -> Result<Vec<IpAddr>, Unresolved> {
    // Tests send an already admitted request to a mock on this machine.
    if public_address(ip) || (cfg!(test) && ip.is_loopback()) {
        Ok(vec![ip])
    } else {
        Err(Unresolved::Refused)
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn guarded(host: String) -> Result<Vec<SocketAddr>, BoxError> {
    match checked(&host).await {
        // Port 0 is replaced with the port of the request.
        Ok(ips) => Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect()),
        Err(Unresolved::Refused) => Err(Box::new(Refused)),
        Err(Unresolved::Lookup) => Err("destination lookup failed".into()),
    }
}

/// The resolver behind every egress connection. The HTTP client connects to
/// exactly the addresses returned here, so the checked answer is the one used.
pub(crate) struct Guard;

impl reqwest::dns::Resolve for Guard {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = guarded(host).await?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

impl mcp_http::dns::Resolve for Guard {
    fn resolve(&self, name: mcp_http::dns::Name) -> mcp_http::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = guarded(host).await?;
            Ok(Box::new(addrs.into_iter()) as mcp_http::dns::Addrs)
        })
    }
}

/// The shared client for plugin- and admin-chosen destinations. Cheap to
/// clone. Callers still pass each destination URL through [`admit`], because
/// a literal address never reaches the resolver.
#[derive(Clone)]
pub struct Client(reqwest::Client);

impl Client {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self(
            reqwest::Client::builder()
                // Tests reach plain-HTTP mocks on this machine.
                .https_only(!cfg!(test))
                .no_proxy()
                .dns_resolver(Arc::new(Guard))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(25))
                .user_agent(concat!("Hoot/", env!("CARGO_PKG_VERSION")))
                .build()?,
        ))
    }

    /// Wrap the app-wide client for a caller that only ever reaches the
    /// fixed provider hosts compiled into this binary.
    pub(crate) fn first_party(http: reqwest::Client) -> Self {
        Self(http)
    }
}

impl std::ops::Deref for Client {
    type Target = reqwest::Client;

    fn deref(&self) -> &reqwest::Client {
        &self.0
    }
}

/// Tests hand a plain client to code that sends through a local mock.
#[cfg(test)]
impl From<reqwest::Client> for Client {
    fn from(http: reqwest::Client) -> Self {
        Self(http)
    }
}

/// Scripted DNS answers for tests. Nothing here exists in a release build.
/// A script belongs to the thread that wrote it, which for a default
/// `#[tokio::test]` is the whole test, so tests cannot see each other's names.
#[cfg(test)]
pub(crate) mod fake_dns {
    use std::{
        cell::RefCell,
        collections::{HashMap, VecDeque},
        net::IpAddr,
    };

    #[derive(Clone)]
    pub(crate) enum Answer {
        /// Checked exactly like an answer from the system resolver.
        Real(Vec<IpAddr>),
        /// A mock on this machine standing in for a public service.
        Mock(IpAddr),
    }

    #[derive(Default)]
    struct Script {
        answers: VecDeque<Answer>,
        lookups: usize,
    }

    thread_local! {
        static NAMES: RefCell<HashMap<String, Script>> = RefCell::default();
    }

    /// Successive lookups of `host` get successive answers. The last repeats.
    pub(crate) fn script(host: &str, answers: impl IntoIterator<Item = Answer>) {
        let script = Script {
            answers: answers.into_iter().collect(),
            lookups: 0,
        };
        NAMES.with_borrow_mut(|names| names.insert(host.to_owned(), script));
    }

    /// Every lookup of `host` returns these addresses.
    pub(crate) fn answer(host: &str, ips: &[&str]) {
        let ips = ips.iter().map(|ip| ip.parse().unwrap()).collect();
        script(host, [Answer::Real(ips)]);
    }

    pub(crate) fn lookups(host: &str) -> usize {
        NAMES.with_borrow(|names| names.get(host).map_or(0, |script| script.lookups))
    }

    pub(super) fn next(host: &str) -> Option<Answer> {
        NAMES.with_borrow_mut(|names| {
            let script = names.get_mut(host)?;
            script.lookups += 1;
            if script.answers.len() > 1 {
                script.answers.pop_front()
            } else {
                script.answers.front().cloned()
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, response::Redirect, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ip(raw: &str) -> IpAddr {
        raw.parse().unwrap()
    }

    #[test]
    fn only_ordinary_global_unicast_addresses_are_public() {
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "192.0.1.1",
            "198.17.255.255",
            "198.20.0.1",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2a00:1450:4001::1",
            "2001:200::1",
        ] {
            assert!(public_address(ip(public)), "{public}");
        }
        for private in [
            // IPv4: unspecified, private, CGNAT, loopback, link-local and
            // metadata, special use, documentation, benchmarking, multicast,
            // reserved and broadcast.
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.100.100.200",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.0.1",
            "169.254.169.254",
            "172.16.0.2",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.1",
            "192.168.255.255",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.7",
            "203.0.113.7",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            // IPv6: unspecified, loopback, mapped, compatible and translated
            // IPv4, link-local, site-local, unique local, multicast,
            // documentation, Teredo and 6to4.
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:1.1.1.1",
            "::127.0.0.1",
            "::ffff:0:127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b::a00:1",
            "64:ff9b:1::a00:1",
            "100::1",
            "fe80::1",
            "fec0::1",
            "fc00::1",
            "fd00::1",
            "fd00:ec2::254",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2001:10::1",
            "2002:7f00:1::",
            "2002:a00:1::1",
            "3fff::1",
            "4000::1",
        ] {
            assert!(!public_address(ip(private)), "{private}");
        }
    }

    #[test]
    fn one_non_public_address_refuses_the_whole_answer() {
        let public = ip("1.1.1.1");
        assert!(all_public(&[public, ip("2606:4700:4700::1111")]));
        assert!(!all_public(&[]));
        for bad in ["10.0.0.1", "127.0.0.1", "169.254.169.254", "::1", "fd00::1"] {
            assert!(!all_public(&[public, ip(bad)]), "{bad}");
            assert!(!all_public(&[ip(bad), public]), "{bad}");
        }
    }

    #[test]
    fn literal_addresses_and_local_names_are_refused_without_dns() {
        for ok in [
            "https://api.example.com/v1",
            "https://tenant.queue.example:8443",
            "https://1.1.1.1/",
            "https://[2606:4700:4700::1111]/",
        ] {
            assert_eq!(admit(&Url::parse(ok).unwrap()), Ok(()), "{ok}");
        }
        for refused in [
            "https://127.0.0.1/",
            "https://127.1/",
            "https://2130706433/",
            "https://0x7f.0.0.1/",
            "https://10.0.0.8:8443/",
            "https://169.254.169.254/latest",
            "https://192.168.1.1/",
            "https://0.0.0.0/",
            "https://[::1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://[::ffff:a00:1]/",
            "https://[fe80::1]/",
            "https://[fd00::1]/",
            "https://[64:ff9b::a00:1]/",
            "https://localhost/",
            "https://LOCALHOST./",
            "https://queue.localhost/",
            "https://queue/",
            "https://queue.local/",
            "https://queue.default.svc.cluster.local/",
            "https://queue.internal/",
            "https://queue.corp/",
            "https://router.lan/",
            "https://nas.home.arpa/",
            "data:text/plain,hello",
        ] {
            assert_eq!(
                admit(&Url::parse(refused).unwrap()),
                Err(Refused),
                "{refused}"
            );
        }
    }

    #[tokio::test]
    async fn a_name_is_refused_when_any_resolved_address_is_not_public() {
        fake_dns::answer("mixed.egress.example", &["1.1.1.1", "10.0.0.5"]);
        fake_dns::answer("mapped.egress.example", &["::ffff:127.0.0.1"]);
        fake_dns::answer("empty.egress.example", &[]);
        fake_dns::answer(
            "public.egress.example",
            &["1.1.1.1", "2606:4700:4700::1111"],
        );
        for host in ["mixed", "mapped"] {
            let url = Url::parse(&format!("https://{host}.egress.example/x")).unwrap();
            assert!(
                matches!(resolve(&url).await, Err(Unresolved::Refused)),
                "{host}"
            );
        }
        let empty = Url::parse("https://empty.egress.example/x").unwrap();
        assert!(matches!(resolve(&empty).await, Err(Unresolved::Lookup)));
        let url = Url::parse("https://public.egress.example:8443/x").unwrap();
        assert_eq!(
            resolve(&url).await.unwrap(),
            [
                "1.1.1.1:8443".parse().unwrap(),
                "[2606:4700:4700::1111]:8443".parse::<SocketAddr>().unwrap()
            ]
        );
        assert_eq!(fake_dns::lookups("public.egress.example"), 1);
        // No request leaves for a refused name, and the caller can tell why.
        let error = Client::new()
            .unwrap()
            .get("http://mixed.egress.example/x")
            .send()
            .await
            .unwrap_err();
        assert!(refused(&error));
        assert!(error.is_connect());
        let literal = Url::parse("https://10.0.0.5/x").unwrap();
        assert!(matches!(resolve(&literal).await, Err(Unresolved::Refused)));
    }

    async fn mock(hits: Arc<AtomicUsize>) -> SocketAddr {
        let seen = hits.clone();
        let router = Router::new()
            .route(
                "/",
                get(move || {
                    let seen = seen.clone();
                    async move {
                        seen.fetch_add(1, Ordering::Relaxed);
                        "ok"
                    }
                }),
            )
            .route("/moved", get(|| async { Redirect::temporary("/") }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        addr
    }

    #[tokio::test]
    async fn a_connection_uses_the_checked_answer_and_not_a_later_one() {
        let hits = Arc::new(AtomicUsize::new(0));
        let addr = mock(hits.clone()).await;
        let host = "pinned.egress.example";
        fake_dns::script(
            host,
            [
                fake_dns::Answer::Mock(addr.ip()),
                fake_dns::Answer::Real(vec![ip("10.0.0.9")]),
            ],
        );
        let url = format!("http://{host}:{}/", addr.port());
        let client = Client::new().unwrap();
        // One lookup serves the check and the connection. Had the client
        // asked again to connect, it would have received the second answer.
        assert_eq!(
            client.get(&url).send().await.unwrap().text().await.unwrap(),
            "ok"
        );
        assert_eq!(fake_dns::lookups(host), 1);
        // The open connection stays on the checked address.
        assert!(client.get(&url).send().await.unwrap().status().is_success());
        assert_eq!(
            (fake_dns::lookups(host), hits.load(Ordering::Relaxed)),
            (1, 2)
        );
        // A new connection is checked again and the changed answer is refused.
        let error = Client::new().unwrap().get(&url).send().await.unwrap_err();
        assert!(refused(&error));
        assert_eq!(
            (fake_dns::lookups(host), hits.load(Ordering::Relaxed)),
            (2, 2)
        );
    }

    #[tokio::test]
    async fn redirects_are_returned_and_never_followed() {
        let hits = Arc::new(AtomicUsize::new(0));
        let addr = mock(hits.clone()).await;
        let host = "redirect.egress.example";
        fake_dns::script(host, [fake_dns::Answer::Mock(addr.ip())]);
        let response = Client::new()
            .unwrap()
            .get(format!("http://{host}:{}/moved", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(hits.load(Ordering::Relaxed), 0);
    }
}
