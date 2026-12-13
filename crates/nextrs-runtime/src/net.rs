//! Outbound network policy and the HTTP client for JavaScript `fetch`, as
//! an explicit capability.
//!
//! Without a [`NetworkConfig`] JavaScript has no network access at all.
//! With one, a request is sent only if:
//!
//! 1. its URL is `http`/`https`, carries no credentials, and its scheme,
//!    host and port match an [`AllowRule`] (checked before any DNS lookup);
//! 2. every address its host resolves to is public, or inside an
//!    explicitly allowed [`AddrRange`]. The resolver that performs this
//!    check is the one the HTTP client connects with, so the addresses
//!    checked are the addresses connected to (no second lookup that DNS
//!    rebinding could answer differently). IP-literal hosts are checked
//!    the same way before connecting;
//! 3. after a redirect, steps 1 and 2 pass again for the new location.
//!
//! Proxies from the environment are ignored, the client never retries, and
//! HTTP/1.1 is used (as Node's `fetch`). Requests run on a dedicated Tokio
//! runtime shared by all isolates, so neither DNS, TLS nor body decoding
//! runs on a V8 thread, and isolate restarts do not tear down the pool.
//!
//! The same policy governs outbound TCP client sockets (`node:net`,
//! `node:tls`; `sockets.rs`), which `tcp://host:port` rules allow. A rule
//! allows one capability only: an HTTP(S) rule never authorises a socket,
//! and a `tcp` rule never authorises a request. Sockets follow the same
//! steps: rule match before DNS, every resolved address checked, connect
//! only to the checked addresses.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::sync::{mpsc, oneshot};
use url::{Host, Url};

use crate::metrics::{self, Counters};

/// Most redirects one fetch follows (the Fetch standard's limit).
const MAX_REDIRECTS: usize = 20;

/// Request headers JavaScript may not set: they control framing or the
/// connection, or would let a request claim another host (the URL names
/// the host; `fetch` drops a caller's `Host` before it gets here, as
/// Node's does). `Content-Length` travels separately
/// ([`FetchRequest::content_length`]).
pub(crate) fn forbidden_request_header(name: &str) -> bool {
    matches!(
        name,
        "connection" | "keep-alive" | "transfer-encoding" | "upgrade" | "te" | "trailer" | "host"
    ) || name.starts_with("proxy-")
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

/// What a rule allows: HTTP or HTTPS requests (`fetch`, external rewrites,
/// remote images), or raw TCP client sockets (`node:net`, `node:tls`, with
/// or without TLS). Different capabilities: a request rule never allows a
/// socket to the same host and port, and a socket rule never allows a
/// request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
    Tcp,
}

impl Scheme {
    fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Tcp => "tcp",
        }
    }
}

/// A destination JavaScript may request: one scheme, one host (or every
/// subdomain of one), one port.
///
/// Parsed from `host`, `host:port`, `scheme://host[:port]` or
/// `*.domain[:port]`. Without a scheme only `https` is allowed; without a
/// port only the scheme's default port. A socket rule is `tcp://host:port`
/// (the port is mandatory: raw sockets have no default port).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowRule {
    scheme: Scheme,
    host: HostPattern,
    port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    Domain(String),
    /// `*.example.com`: strict subdomains of `example.com`.
    Subdomains(String),
    Ip(IpAddr),
}

/// `example.com.` and `example.com` name the same host.
fn normalize_domain(domain: &str) -> &str {
    domain.strip_suffix('.').unwrap_or(domain)
}

impl FromStr for AllowRule {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("tcp://"))
        {
            return Self::parse_tcp(text, &text[6..]);
        }
        let with_scheme = if text.contains("://") {
            text.to_owned()
        } else {
            format!("https://{text}")
        };
        let (wildcard, parse_from) = match with_scheme.split_once("://*.") {
            Some((scheme, rest)) => (true, format!("{scheme}://{rest}")),
            None => (false, with_scheme.clone()),
        };
        let url = Url::parse(&parse_from).map_err(|e| format!("'{text}': {e}"))?;
        let scheme = match url.scheme() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => {
                return Err(format!("'{text}': only http, https and tcp can be allowed"));
            }
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err(format!("'{text}': credentials are not allowed"));
        }
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(format!(
                "'{text}': give an origin (scheme, host, port), not a path"
            ));
        }
        let port = url
            .port_or_known_default()
            .ok_or_else(|| format!("'{text}': no port"))?;
        let host = host_pattern(text, url.host(), wildcard)?;
        Ok(Self { scheme, host, port })
    }
}

impl AllowRule {
    /// `tcp://host:port`, `tcp://[v6]:port`, `tcp://*.domain:port`. The port
    /// is mandatory and the host is parsed as a URL host (so numeric IPv4
    /// forms and IDNA names normalise as they do for http rules).
    fn parse_tcp(text: &str, rest: &str) -> Result<Self, String> {
        if rest.contains(['/', '?', '#', '@']) {
            return Err(format!(
                "'{text}': a tcp rule is tcp://host:port, without a path or credentials"
            ));
        }
        let no_port = || format!("'{text}': a tcp rule needs a port (tcp://host:port)");
        let (host, port) = if let Some(after) = rest.strip_prefix('[') {
            let (ip, port) = after.split_once("]:").ok_or_else(no_port)?;
            (format!("[{ip}]"), port)
        } else {
            let (host, port) = rest.rsplit_once(':').ok_or_else(no_port)?;
            (host.to_owned(), port)
        };
        let port: u16 = port
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| format!("'{text}': '{port}' is not a port"))?;
        let (wildcard, host) = match host.strip_prefix("*.") {
            Some(host) => (true, host.to_owned()),
            None => (false, host),
        };
        if host.is_empty() {
            return Err(format!("'{text}': not a host"));
        }
        let url = Url::parse(&format!("http://{host}/")).map_err(|e| format!("'{text}': {e}"))?;
        if url.port().is_some() || url.path() != "/" {
            return Err(format!("'{text}': not a host"));
        }
        let host = host_pattern(text, url.host(), wildcard)?;
        Ok(Self {
            scheme: Scheme::Tcp,
            host,
            port,
        })
    }

    pub fn scheme(&self) -> Scheme {
        self.scheme
    }
}

fn host_pattern(
    text: &str,
    host: Option<Host<&str>>,
    wildcard: bool,
) -> Result<HostPattern, String> {
    Ok(match host {
        Some(Host::Domain(domain)) => {
            let domain = normalize_domain(domain).to_owned();
            if domain.contains('*') {
                return Err(format!(
                    "'{text}': '*' is only allowed as a leading '*.' label"
                ));
            }
            if wildcard {
                if domain.split('.').filter(|label| !label.is_empty()).count() < 2 {
                    return Err(format!(
                        "'{text}': a wildcard needs a domain with at least two labels"
                    ));
                }
                HostPattern::Subdomains(domain)
            } else {
                HostPattern::Domain(domain)
            }
        }
        Some(Host::Ipv4(ip)) if !wildcard => HostPattern::Ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) if !wildcard => HostPattern::Ip(IpAddr::V6(ip)),
        _ => return Err(format!("'{text}': not a host")),
    })
}

impl fmt::Display for AllowRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = self.scheme.as_str();
        match &self.host {
            HostPattern::Domain(d) => write!(f, "{scheme}://{d}:{}", self.port),
            HostPattern::Subdomains(d) => write!(f, "{scheme}://*.{d}:{}", self.port),
            HostPattern::Ip(IpAddr::V6(ip)) => write!(f, "{scheme}://[{ip}]:{}", self.port),
            HostPattern::Ip(ip) => write!(f, "{scheme}://{ip}:{}", self.port),
        }
    }
}

impl AllowRule {
    fn matches(&self, scheme: Scheme, host: &Host<&str>, port: u16) -> bool {
        self.scheme == scheme && self.port == port && self.matches_host(host)
    }

    /// The host alone, for any scheme and port (`dns.lookup`).
    fn matches_host(&self, host: &Host<&str>) -> bool {
        match (&self.host, host) {
            (HostPattern::Domain(rule), Host::Domain(domain)) => rule == normalize_domain(domain),
            (HostPattern::Subdomains(rule), Host::Domain(domain)) => normalize_domain(domain)
                .strip_suffix(rule.as_str())
                .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.')),
            (HostPattern::Ip(rule), Host::Ipv4(ip)) => *rule == IpAddr::V4(*ip),
            (HostPattern::Ip(rule), Host::Ipv6(ip)) => *rule == IpAddr::V6(*ip),
            _ => false,
        }
    }
}

/// Parses a host as JavaScript gives it to `net.connect` or `dns.lookup`:
/// a domain (IDNA-normalised, trailing dot kept for the rule match), an
/// IPv4 literal in any numeric form, or an IPv6 literal with or without
/// brackets. Returns `None` for anything that is not a host.
pub(crate) fn parse_host(host: &str) -> Option<Host<String>> {
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    if host.contains(':') && !host.starts_with('[') {
        return host.parse::<Ipv6Addr>().ok().map(Host::Ipv6);
    }
    Host::parse(host).ok()
}

fn host_ref(host: &Host<String>) -> Host<&str> {
    match host {
        Host::Domain(domain) => Host::Domain(domain.as_str()),
        Host::Ipv4(ip) => Host::Ipv4(*ip),
        Host::Ipv6(ip) => Host::Ipv6(*ip),
    }
}

fn tcp_origin(host: &Host<String>, port: u16) -> String {
    match host {
        Host::Ipv6(ip) => format!("tcp://[{ip}]:{port}"),
        other => format!("tcp://{other}:{port}"),
    }
}

/// An address range that may be connected to although it is not public
/// (loopback, private, link-local, ...): `127.0.0.1`, `10.0.0.0/8`, `::1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddrRange {
    network: IpAddr,
    prefix: u8,
}

impl FromStr for AddrRange {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (addr, prefix) = match text.trim().split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (text.trim(), None),
        };
        let network: IpAddr = addr
            .parse()
            .map_err(|_| format!("'{text}': not an IP address"))?;
        let network = network.to_canonical();
        let max = if network.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("'{text}': bad prefix length"))?,
            None => max,
        };
        if prefix == 0 {
            return Err(format!(
                "'{text}': a /0 range would allow every address; list ranges explicitly"
            ));
        }
        Ok(Self { network, prefix })
    }
}

impl fmt::Display for AddrRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network, self.prefix)
    }
}

/// Well-known cloud instance-metadata service addresses, with the service.
/// All are non-public, so the policy refuses them unless an
/// `--net-allow-addr` range covers them; on a host that serves one, such a
/// range lets application code (and its dependencies) read the instance's
/// credentials.
pub const METADATA_ADDRESSES: [(IpAddr, &str); 8] = [
    (
        IpAddr::V4(std::net::Ipv4Addr::new(169, 254, 169, 254)),
        "instance metadata (AWS, Azure, Google Cloud, Oracle Cloud, OpenStack and others)",
    ),
    (
        IpAddr::V4(std::net::Ipv4Addr::new(169, 254, 170, 2)),
        "AWS ECS task metadata and credentials",
    ),
    (
        IpAddr::V6(std::net::Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)),
        "AWS instance metadata over IPv6",
    ),
    (
        IpAddr::V4(std::net::Ipv4Addr::new(169, 254, 170, 23)),
        "AWS EKS Pod Identity credentials",
    ),
    (
        IpAddr::V6(std::net::Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x23)),
        "AWS EKS Pod Identity credentials over IPv6",
    ),
    (
        IpAddr::V6(std::net::Ipv6Addr::new(0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254)),
        "Google Cloud instance metadata over IPv6",
    ),
    (
        IpAddr::V4(std::net::Ipv4Addr::new(100, 100, 100, 200)),
        "Alibaba Cloud instance metadata",
    ),
    (
        IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 0, 192)),
        "Oracle Cloud instance metadata (legacy address)",
    ),
];

impl AddrRange {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.network, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX << (32 - u32::from(self.prefix));
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX << (128 - u32::from(self.prefix));
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

fn in_v4(ip: Ipv4Addr, net: [u8; 4], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(ip) & mask == u32::from(Ipv4Addr::from(net)) & mask
}

fn in_v6(ip: Ipv6Addr, net: u128, prefix: u32) -> bool {
    let mask = u128::MAX << (128 - prefix);
    u128::from(ip) & mask == net & mask
}

/// Why an address is not public, or `None` if it is.
fn non_public(ip: IpAddr) -> Option<&'static str> {
    match ip.to_canonical() {
        IpAddr::V4(ip) => non_public_v4(ip),
        IpAddr::V6(ip) => non_public_v6(ip),
    }
}

fn non_public_v4(ip: Ipv4Addr) -> Option<&'static str> {
    const RANGES: &[([u8; 4], u32, &str)] = &[
        ([0, 0, 0, 0], 8, "unspecified"),
        ([10, 0, 0, 0], 8, "private"),
        ([100, 64, 0, 0], 10, "shared address space"),
        ([127, 0, 0, 0], 8, "loopback"),
        // Includes cloud metadata services (169.254.169.254).
        ([169, 254, 0, 0], 16, "link-local"),
        ([172, 16, 0, 0], 12, "private"),
        ([192, 0, 0, 0], 24, "IETF protocol assignment"),
        ([192, 0, 2, 0], 24, "documentation"),
        ([192, 88, 99, 0], 24, "6to4 relay"),
        ([192, 168, 0, 0], 16, "private"),
        ([198, 18, 0, 0], 15, "benchmarking"),
        ([198, 51, 100, 0], 24, "documentation"),
        ([203, 0, 113, 0], 24, "documentation"),
        ([224, 0, 0, 0], 4, "multicast"),
        ([240, 0, 0, 0], 4, "reserved"),
    ];
    RANGES
        .iter()
        .find(|(net, prefix, _)| in_v4(ip, *net, *prefix))
        .map(|(_, _, class)| *class)
}

fn non_public_v6(ip: Ipv6Addr) -> Option<&'static str> {
    let bits = u128::from(ip);
    // NAT64 (RFC 6052 well-known prefix): judge the embedded IPv4 address.
    if in_v6(ip, 0x0064_ff9b_0000_0000_0000_0000_0000_0000, 96) {
        return non_public_v4(Ipv4Addr::from(bits as u32));
    }
    // Only global unicast (2000::/3) is public; that excludes loopback,
    // unspecified, IPv4-compatible, unique-local (fc00::/7, including
    // fd00:ec2::254), link-local, site-local and multicast.
    if !in_v6(ip, 0x2000 << 112, 3) {
        return Some(if ip.is_loopback() {
            "loopback"
        } else if ip.is_unspecified() {
            "unspecified"
        } else if in_v6(ip, 0xfc00 << 112, 7) {
            "unique local"
        } else if in_v6(ip, 0xfe80 << 112, 10) {
            "link-local"
        } else if in_v6(ip, 0xff00 << 112, 8) {
            "multicast"
        } else {
            "not global unicast"
        });
    }
    const RANGES: &[(u128, u32, &str)] = &[
        // IETF protocol assignments, including Teredo (2001::/32).
        (0x2001_0000 << 96, 23, "IETF protocol assignment"),
        (0x2001_0db8 << 96, 32, "documentation"),
        // 6to4 tunnels to arbitrary IPv4 addresses.
        (0x2002 << 112, 16, "6to4"),
        (0x3fff << 112, 20, "documentation"),
    ];
    RANGES
        .iter()
        .find(|(net, prefix, _)| in_v6(ip, *net, *prefix))
        .map(|(_, _, class)| *class)
}

/// Where JavaScript may send requests. Empty: nowhere.
#[derive(Debug, Clone, Default)]
pub struct NetworkPolicy {
    pub allow: Vec<AllowRule>,
    pub allow_addrs: Vec<AddrRange>,
}

/// Why a request was refused by the policy. Messages name the origin,
/// never the path or query (which may carry tokens).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denied {
    Scheme(String),
    Credentials,
    NoHost,
    NotAllowed(String),
    Address { addr: IpAddr, class: &'static str },
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scheme(scheme) => write!(f, "the '{scheme}:' scheme is not supported"),
            Self::Credentials => f.write_str("URLs with credentials are not allowed"),
            Self::NoHost => f.write_str("the URL has no host"),
            Self::NotAllowed(origin) => {
                write!(f, "{origin} is not allowed by the NextRS network policy")
            }
            Self::Address { addr, class } => write!(
                f,
                "{addr} is a {class} address, not allowed by the NextRS network policy"
            ),
        }
    }
}

impl std::error::Error for Denied {}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

impl NetworkPolicy {
    /// Checks a URL before any lookup: scheme, credentials, allowlist, and
    /// the address of an IP-literal host.
    pub fn check_url(&self, url: &Url) -> Result<(), Denied> {
        let scheme = match url.scheme() {
            "https" => Scheme::Https,
            "http" => Scheme::Http,
            other => return Err(Denied::Scheme(other.to_owned())),
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Denied::Credentials);
        }
        let host = url.host().ok_or(Denied::NoHost)?;
        let port = url.port_or_known_default().ok_or(Denied::NoHost)?;
        if !self
            .allow
            .iter()
            .any(|rule| rule.matches(scheme, &host, port))
        {
            return Err(Denied::NotAllowed(origin(url)));
        }
        match host {
            Host::Ipv4(ip) => self.check_addr(IpAddr::V4(ip)),
            Host::Ipv6(ip) => self.check_addr(IpAddr::V6(ip)),
            Host::Domain(_) => Ok(()),
        }
    }

    /// Whether any rule allows sockets at all (the capability exists).
    pub fn allows_sockets(&self) -> bool {
        self.allow.iter().any(|rule| rule.scheme == Scheme::Tcp)
    }

    /// Checks a socket destination before any lookup: a `tcp` rule must
    /// match the host and port, and an IP-literal host must be an allowed
    /// address. Returns the parsed host, which the caller resolves (or
    /// connects to, for a literal). Hosts are parsed as URL hosts, so
    /// `2130706433`, `0x7f.1` and `::ffff:127.0.0.1` are judged as the
    /// loopback addresses they are.
    pub fn check_tcp(&self, host: &str, port: u16) -> Result<Host<String>, Denied> {
        let parsed = parse_host(host).ok_or(Denied::NoHost)?;
        if !self
            .allow
            .iter()
            .any(|rule| rule.matches(Scheme::Tcp, &host_ref(&parsed), port))
        {
            return Err(Denied::NotAllowed(tcp_origin(&parsed, port)));
        }
        match &parsed {
            Host::Ipv4(ip) => self.check_addr(IpAddr::V4(*ip))?,
            Host::Ipv6(ip) => self.check_addr(IpAddr::V6(*ip))?,
            Host::Domain(_) => {}
        }
        Ok(parsed)
    }

    /// Whether `dns.lookup` may resolve a name: only names some rule allows
    /// (for any scheme and port), so lookups cannot carry data to
    /// arbitrary domains. The answer is still checked address by address.
    pub fn check_lookup(&self, host: &str) -> Result<Host<String>, Denied> {
        let parsed = parse_host(host).ok_or(Denied::NoHost)?;
        if !self
            .allow
            .iter()
            .any(|rule| rule.matches_host(&host_ref(&parsed)))
        {
            return Err(Denied::NotAllowed(match &parsed {
                Host::Ipv6(ip) => format!("[{ip}]"),
                other => other.to_string(),
            }));
        }
        Ok(parsed)
    }

    /// Every metadata address ([`METADATA_ADDRESSES`]) an allowed range
    /// covers, with that range and the service: the operator is warned at
    /// start, because `--net-allow-addr` applies to every allowed
    /// destination, not to one rule.
    /// An IPv4 address is also checked in its NAT64 form (`64:ff9b::/96`),
    /// which the address check judges by the embedded IPv4 address.
    pub fn allowed_metadata_addresses(&self) -> Vec<(AddrRange, IpAddr, &'static str)> {
        let nat64 = |addr: &IpAddr| match addr {
            IpAddr::V4(v4) => {
                let [a, b, c, d] = v4.octets();
                Some(IpAddr::V6(std::net::Ipv6Addr::new(
                    0x64,
                    0xff9b,
                    0,
                    0,
                    0,
                    0,
                    u16::from_be_bytes([a, b]),
                    u16::from_be_bytes([c, d]),
                )))
            }
            IpAddr::V6(_) => None,
        };
        METADATA_ADDRESSES
            .iter()
            .flat_map(|(addr, service)| {
                std::iter::once((*addr, *service)).chain(nat64(addr).map(|n| (n, *service)))
            })
            .filter_map(|(addr, service)| {
                self.allow_addrs
                    .iter()
                    .find(|range| range.contains(addr))
                    .map(|range| (*range, addr, service))
            })
            .collect()
    }

    /// An address may be connected to if it is public or explicitly allowed.
    pub fn check_addr(&self, addr: IpAddr) -> Result<(), Denied> {
        match non_public(addr) {
            None => Ok(()),
            Some(_) if self.allow_addrs.iter().any(|r| r.contains(addr)) => Ok(()),
            Some(class) => Err(Denied::Address { addr, class }),
        }
    }
}

/// Limits applied to every outbound request.
#[derive(Debug, Clone)]
pub struct NetworkLimits {
    /// Connecting, per address tried.
    pub connect_timeout: Duration,
    /// From sending the request to receiving the response head, including
    /// connecting, redirects, and uploading a request body.
    pub headers_timeout: Duration,
    /// Longest wait for the next chunk of a response body.
    pub body_idle_timeout: Duration,
    /// Response body bytes (after content decoding) per fetch.
    pub max_response_bytes: u64,
    /// Fetches in flight per isolate; more fail at once.
    pub max_in_flight_per_isolate: usize,
    /// How long an idle pooled connection may be reused. It must be shorter
    /// than the upstream's own keep-alive: a connection the upstream closes
    /// just as a request is sent on it fails that request (a reset, not a
    /// retry). Node closes idle connections after 5 s, so 4 s, as Node's
    /// fetch (undici) uses.
    pub pool_idle_timeout: Duration,
}

impl Default for NetworkLimits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            headers_timeout: Duration::from_secs(30),
            body_idle_timeout: Duration::from_secs(30),
            max_response_bytes: 32 * 1024 * 1024,
            max_in_flight_per_isolate: 256,
            pool_idle_timeout: Duration::from_secs(4),
        }
    }
}

/// Limits applied to outbound TCP sockets (`node:net`, `node:tls`).
#[derive(Debug, Clone)]
pub struct SocketLimits {
    /// Open and connecting sockets per isolate; more fail at once with
    /// `ERR_NEXTRS_NET_LIMIT`. The process as a whole never holds more than
    /// `isolates` times this.
    pub max_per_isolate: usize,
    /// Connecting, per address tried.
    pub connect_timeout: Duration,
    /// Name lookups in flight across the process (each occupies a blocking
    /// thread while `getaddrinfo` runs); more wait their turn.
    pub max_dns_in_flight: usize,
    /// Longest wait for one name lookup, queueing included.
    pub dns_timeout: Duration,
}

impl Default for SocketLimits {
    fn default() -> Self {
        Self {
            max_per_isolate: 64,
            connect_timeout: Duration::from_secs(10),
            max_dns_in_flight: 16,
            dns_timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NetworkConfig {
    pub policy: NetworkPolicy,
    pub limits: NetworkLimits,
    pub sockets: SocketLimits,
    /// Certificate authorities trusted beside the built-in (Mozilla) roots,
    /// DER-encoded: a private CA, as Node's NODE_EXTRA_CA_CERTS adds one.
    /// Certificates are always verified (chain, name, validity).
    pub extra_roots: Vec<Vec<u8>>,
    /// Socket destinations (each covered by a `tcp` rule in `policy.allow`)
    /// for which application code may pass `rejectUnauthorized: false` to
    /// `tls.connect`. Empty by default: the operator opts in per
    /// destination; the application alone cannot turn verification off.
    /// Such connections are logged and counted.
    pub tls_insecure: Vec<AllowRule>,
}

impl NetworkConfig {
    /// Adds a destination to `tls_insecure`: a `tcp` rule that some `tcp`
    /// allow rule covers (the same host and port, or a wildcard rule the
    /// host falls under).
    pub fn add_tls_insecure(&mut self, rule: AllowRule) -> Result<(), String> {
        if rule.scheme != Scheme::Tcp {
            return Err(format!("'{rule}': only tcp://host:port destinations"));
        }
        let covered = self.policy.allow.iter().any(|allowed| {
            allowed.scheme == Scheme::Tcp
                && allowed.port == rule.port
                && match (&allowed.host, &rule.host) {
                    (a, b) if a == b => true,
                    (HostPattern::Subdomains(_), HostPattern::Domain(domain)) => {
                        allowed.matches_host(&Host::Domain(domain.as_str()))
                    }
                    _ => false,
                }
        });
        if !covered {
            return Err(format!(
                "'{rule}' is not allowed by --net-allow; list it there first"
            ));
        }
        if !self.tls_insecure.contains(&rule) {
            self.tls_insecure.push(rule);
        }
        Ok(())
    }

    /// The trust anchors for TLS: the built-in roots plus `extra_roots`.
    pub(crate) fn root_store(&self) -> Result<rustls::RootCertStore, String> {
        let mut roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        for der in &self.extra_roots {
            roots
                .add(rustls::pki_types::CertificateDer::from(der.clone()))
                .map_err(|e| format!("extra CA certificate: {e}"))?;
        }
        Ok(roots)
    }

    /// Adds every certificate of a PEM bundle as a trust anchor; returns
    /// how many. Refuses a bundle without certificates, or one a trust
    /// anchor cannot be made from.
    pub fn add_ca_pem(&mut self, pem: &[u8]) -> Result<usize, String> {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        let mut added = 0;
        for cert in CertificateDer::pem_slice_iter(pem) {
            let cert = cert.map_err(|e| format!("not a PEM certificate: {e}"))?;
            webpki_anchor(&cert)?;
            self.extra_roots.push(cert.to_vec());
            added += 1;
        }
        if added == 0 {
            return Err("no certificate in the file".into());
        }
        Ok(added)
    }
}

fn webpki_anchor(cert: &rustls::pki_types::CertificateDer<'_>) -> Result<(), String> {
    let mut store = rustls::RootCertStore::empty();
    store
        .add(cert.clone())
        .map_err(|e| format!("not usable as a trust anchor: {e}"))
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a fetch failed. `code()` is what JavaScript sees as `cause.code`
/// (Node/undici codes where one applies); `reason()` is the metric label.
#[derive(Debug, Clone)]
pub(crate) enum FetchError {
    Denied(Denied),
    Invalid(String),
    /// The caller's `Content-Length` is not a length.
    InvalidContentLength,
    /// The body is longer or shorter than the caller's `Content-Length`.
    LengthMismatch,
    Dns(String),
    Refused,
    ConnectTimeout,
    HeadersTimeout,
    BodyTimeout,
    TooLarge(u64),
    Redirect(String),
    Network(String),
}

impl FetchError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Denied(_) => "ERR_NEXTRS_NET_DENIED",
            Self::Invalid(_) => "ERR_INVALID_ARG_VALUE",
            Self::InvalidContentLength => "UND_ERR_INVALID_ARG",
            Self::LengthMismatch => "UND_ERR_REQ_CONTENT_LENGTH_MISMATCH",
            Self::Dns(_) => "ENOTFOUND",
            Self::Refused => "ECONNREFUSED",
            Self::ConnectTimeout => "UND_ERR_CONNECT_TIMEOUT",
            Self::HeadersTimeout => "UND_ERR_HEADERS_TIMEOUT",
            Self::BodyTimeout => "UND_ERR_BODY_TIMEOUT",
            Self::TooLarge(_) => "ERR_NEXTRS_NET_RESPONSE_TOO_LARGE",
            Self::Redirect(_) => "ERR_NEXTRS_NET_REDIRECT",
            Self::Network(_) => "UND_ERR_SOCKET",
        }
    }

    pub fn reason(&self) -> usize {
        match self {
            Self::Denied(_) => metrics::FETCH_DENIED,
            Self::Invalid(_) | Self::InvalidContentLength | Self::LengthMismatch => {
                metrics::FETCH_INVALID
            }
            Self::Dns(_) => metrics::FETCH_DNS,
            Self::Refused | Self::Network(_) => metrics::FETCH_NETWORK,
            Self::ConnectTimeout | Self::HeadersTimeout | Self::BodyTimeout => {
                metrics::FETCH_TIMEOUT
            }
            Self::TooLarge(_) => metrics::FETCH_TOO_LARGE,
            Self::Redirect(_) => metrics::FETCH_REDIRECT,
        }
    }

    /// `CODE: message`, the format the JavaScript side parses.
    pub fn to_js(&self) -> String {
        format!("{}: {self}", self.code())
    }

    fn from_reqwest(error: reqwest::Error) -> Self {
        let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
        while let Some(current) = source {
            // `io::Error::source` skips a custom payload: look at it directly.
            let io = current.downcast_ref::<std::io::Error>();
            let failure = current.downcast_ref::<ResolveFailure>().or_else(|| {
                io.and_then(|io| io.get_ref())
                    .and_then(|inner| inner.downcast_ref::<ResolveFailure>())
            });
            if let Some(failure) = failure {
                return match failure {
                    ResolveFailure::Denied(denied) => Self::Denied(denied.clone()),
                    ResolveFailure::Dns(message) => Self::Dns(message.clone()),
                };
            }
            if current.is::<LengthMismatch>()
                || io
                    .and_then(|io| io.get_ref())
                    .is_some_and(|inner| inner.is::<LengthMismatch>())
            {
                return Self::LengthMismatch;
            }
            if io.is_some_and(|io| io.kind() == std::io::ErrorKind::ConnectionRefused) {
                return Self::Refused;
            }
            source = current.source();
        }
        if error.is_timeout() {
            return if error.is_connect() {
                Self::ConnectTimeout
            } else {
                Self::HeadersTimeout
            };
        }
        if error.is_builder() {
            return Self::Invalid(error.without_url().to_string());
        }
        // Never the URL (its query may carry tokens): the error without it,
        // then its causes.
        let error = error.without_url();
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        Self::Network(message)
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(denied) => write!(f, "{denied}"),
            Self::Invalid(message) | Self::Network(message) | Self::Redirect(message) => {
                f.write_str(message)
            }
            Self::InvalidContentLength => f.write_str("invalid content-length header"),
            Self::LengthMismatch => {
                f.write_str("Request body length does not match content-length header")
            }
            Self::Dns(message) => write!(f, "DNS lookup failed: {message}"),
            Self::Refused => f.write_str("connection refused"),
            Self::ConnectTimeout => f.write_str("connect timeout"),
            Self::HeadersTimeout => f.write_str("timed out waiting for the response headers"),
            Self::BodyTimeout => f.write_str("timed out waiting for the response body"),
            Self::TooLarge(limit) => {
                write!(f, "the response body exceeds the {limit}-byte limit")
            }
        }
    }
}

/// Raised by the resolver; found again in reqwest's error chain.
#[derive(Debug)]
enum ResolveFailure {
    Denied(Denied),
    Dns(String),
}

impl fmt::Display for ResolveFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(denied) => write!(f, "{denied}"),
            Self::Dns(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ResolveFailure {}

/// Raised by [`declared_length`]; found again in reqwest's error chain.
#[derive(Debug)]
struct LengthMismatch;

impl fmt::Display for LengthMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Request body length does not match content-length header")
    }
}

impl std::error::Error for LengthMismatch {}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Resolves with the system resolver, then refuses the whole answer if any
/// address is not allowed. The HTTP client connects only to the addresses
/// returned here.
struct PolicyResolver {
    policy: Arc<NetworkPolicy>,
    lookup: Lookup,
}

/// Name resolution: the system resolver, or a scripted one in tests.
pub(crate) type Lookup = Arc<
    dyn Fn(
            String,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = std::io::Result<Vec<SocketAddr>>> + Send>,
        > + Send
        + Sync,
>;

pub(crate) fn system_lookup() -> Lookup {
    Arc::new(|host| {
        Box::pin(async move { Ok(tokio::net::lookup_host((host.as_str(), 0)).await?.collect()) })
    })
}

impl reqwest::dns::Resolve for PolicyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let policy = self.policy.clone();
        let lookup = (self.lookup)(name.as_str().to_owned());
        Box::pin(async move {
            // Boxed once, as `ResolveFailure` (not `Box<ResolveFailure>`),
            // so `FetchError::from_reqwest` can find it again.
            let fail = |failure| -> Box<dyn std::error::Error + Send + Sync> { Box::new(failure) };
            let addrs = lookup
                .await
                .map_err(|e| fail(ResolveFailure::Dns(e.to_string())))?;
            if addrs.is_empty() {
                return Err(fail(ResolveFailure::Dns("no addresses".to_owned())));
            }
            for addr in &addrs {
                policy
                    .check_addr(addr.ip())
                    .map_err(|denied| fail(ResolveFailure::Denied(denied)))?;
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedirectMode {
    Follow,
    Manual,
    Error,
}

pub(crate) enum OutBody {
    None,
    Bytes(Bytes),
    /// Chunks written by JavaScript; consumed by the first request sent.
    Stream(Upload),
}

/// A request body JavaScript streams: its chunks, and whether JavaScript
/// ended it (`op_nextrs_fetch_write_end` sets `finished` before it drops
/// the sender). A channel that closes without `finished` was abandoned:
/// the fetch was aborted, or the body's source failed. Such a body must not
/// end as if complete, or a truncated upload would reach the upstream as a
/// whole request (for a chunked body, hyper writes the terminating chunk
/// when the body stream ends).
pub(crate) struct Upload {
    pub chunks: mpsc::Receiver<Bytes>,
    pub finished: Arc<std::sync::atomic::AtomicBool>,
}

/// A streamed request body abandoned before JavaScript ended it.
#[derive(Debug)]
pub(crate) struct Abandoned;

impl fmt::Display for Abandoned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the request body was abandoned before it ended")
    }
}

impl std::error::Error for Abandoned {}

impl Upload {
    /// The next chunk; `Ok(None)` when JavaScript ended the body.
    pub(crate) async fn next(&mut self) -> Result<Option<Bytes>, Abandoned> {
        match self.chunks.recv().await {
            Some(chunk) => Ok(Some(chunk)),
            None if self.finished.load(std::sync::atomic::Ordering::Acquire) => Ok(None),
            None => Err(Abandoned),
        }
    }
}

pub(crate) struct FetchRequest {
    pub method: reqwest::Method,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: OutBody,
    pub redirect: RedirectMode,
    /// The caller's `Content-Length` ([`parse_content_length`]). Ignored
    /// without a body, as by Node's fetch; a byte body must have exactly
    /// this length; a streamed body is sent with it instead of chunked and
    /// must then be exactly this long ([`declared_length`]).
    pub content_length: Option<u64>,
}

/// Parses a caller's `Content-Length`: decimal digits, or a list of
/// identical values (what repeated headers combine to, which RFC 9110
/// lets a recipient accept). Node's fetch reads the value with `parseInt`,
/// so it also takes leading digits followed by anything else ("11abc");
/// such a value is refused here, as is any other non-numeric value
/// (Node: `UND_ERR_INVALID_ARG`, "invalid content-length header").
pub(crate) fn parse_content_length(value: &str) -> Result<u64, FetchError> {
    let mut length = None;
    for part in value.split(',') {
        let part = part.trim_matches([' ', '\t']);
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(FetchError::InvalidContentLength);
        }
        let parsed: u64 = part.parse().map_err(|_| FetchError::InvalidContentLength)?;
        if length.is_some_and(|first| first != parsed) {
            return Err(FetchError::InvalidContentLength);
        }
        length = Some(parsed);
    }
    length.ok_or(FetchError::InvalidContentLength)
}

/// A streamed request body held to its declared length: the chunk that
/// would exceed it, a chunk after it, or an end before it becomes an error
/// instead, so the request never carries more bytes than its
/// `Content-Length` announced and is never completed with another length.
/// hyper checks none of this: it truncates a chunk that crosses the
/// declared length and stops reading the body once that length is written
/// (the chunk that reaches it is therefore held until the stream ends),
/// which would complete a different message than the one JavaScript
/// wrote. Without a declared length (chunked), an abandoned body
/// ([`Upload`]) becomes an error too, so hyper drops the connection
/// instead of writing the terminating chunk. The error aborts the request
/// and its connection is not reused. A declared length of zero is handled
/// by the caller: hyper does not read such a body at all.
fn declared_length(
    upload: Upload,
    declared: Option<u64>,
) -> impl futures_util::Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    let mismatch = || std::io::Error::other(LengthMismatch);
    let abandoned = || std::io::Error::other(Abandoned);
    futures_util::stream::unfold(
        (upload, declared, false),
        move |(mut upload, remaining, failed)| async move {
            if failed {
                return None;
            }
            let next = match upload.next().await {
                Ok(next) => next,
                Err(Abandoned) => return Some((Err(abandoned()), (upload, remaining, true))),
            };
            let Some(left) = remaining else {
                let chunk = next?;
                return Some((Ok(chunk), (upload, None, false)));
            };
            let Some(chunk) = next else {
                return (left > 0).then(|| (Err(mismatch()), (upload, remaining, true)));
            };
            let Some(left) = left.checked_sub(chunk.len() as u64) else {
                return Some((Err(mismatch()), (upload, remaining, true)));
            };
            if left == 0 && !chunk.is_empty() {
                loop {
                    match upload.next().await {
                        Ok(None) => break,
                        Ok(Some(next)) if next.is_empty() => {}
                        Ok(Some(_)) => return Some((Err(mismatch()), (upload, remaining, true))),
                        Err(Abandoned) => {
                            return Some((Err(abandoned()), (upload, remaining, true)));
                        }
                    }
                }
            }
            Some((Ok(chunk), (upload, Some(left), false)))
        },
    )
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FetchHead {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub url: String,
    pub redirected: bool,
}

pub(crate) enum BodyItem {
    Chunk(Bytes),
    End,
    Error(FetchError),
}

/// A running fetch, seen from the isolate.
pub(crate) struct FetchTask {
    pub head: oneshot::Receiver<Result<FetchHead, FetchError>>,
    pub body: mpsc::Receiver<BodyItem>,
    pub abort: tokio::task::AbortHandle,
}

struct Shared {
    client: reqwest::Client,
    /// The same policy and resolver without response decoding or an
    /// `Accept-Encoding` of its own: external rewrites pass the upstream's
    /// bytes through as next start's proxy does.
    raw_client: reqwest::Client,
    policy: Arc<NetworkPolicy>,
    limits: NetworkLimits,
    counters: Arc<Counters>,
}

/// The process's outbound HTTP client: one runtime, one connection pool.
pub(crate) struct NetClient {
    runtime: Option<tokio::runtime::Runtime>,
    shared: Arc<Shared>,
}

impl Drop for NetClient {
    fn drop(&mut self) {
        // Safe from any context, including inside another runtime.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl NetClient {
    pub fn new(config: &NetworkConfig, counters: Arc<Counters>) -> Result<Self, String> {
        Self::with_lookup(config, counters, system_lookup())
    }

    fn with_lookup(
        config: &NetworkConfig,
        counters: Arc<Counters>,
        lookup: Lookup,
    ) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nextrs-net")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let roots = config.root_store()?;
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        let policy = Arc::new(config.policy.clone());
        let resolver = Arc::new(PolicyResolver {
            policy: policy.clone(),
            lookup,
        });
        let builder = |tls: rustls::ClientConfig| {
            reqwest::Client::builder()
                .tls_backend_preconfigured(tls)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .http1_only()
                .referer(false)
                .connect_timeout(config.limits.connect_timeout)
                .pool_max_idle_per_host(32)
                .pool_idle_timeout(config.limits.pool_idle_timeout)
                .dns_resolver(resolver.clone())
        };
        let client = builder(tls.clone()).build().map_err(|e| e.to_string())?;
        let raw_client = builder(tls)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            runtime: Some(runtime),
            shared: Arc::new(Shared {
                client,
                raw_client,
                policy,
                limits: config.limits.clone(),
                counters,
            }),
        })
    }

    pub fn limits(&self) -> &NetworkLimits {
        &self.shared.limits
    }

    /// Checks the policy for the first URL at once (no lookup), then runs
    /// the request on the network runtime.
    pub fn start(&self, mut request: FetchRequest) -> Result<FetchTask, FetchError> {
        metrics::add(&self.shared.counters.fetch_requests, 1);
        if let Err(denied) = self.shared.policy.check_url(&request.url) {
            let error = FetchError::Denied(denied);
            self.shared.counters.fetch_failed(error.reason());
            return Err(error);
        }
        // A declared length only matters for a streamed body: without a
        // body it is ignored (Node's fetch sends none, or 0), and a byte
        // body is sent with its own length, so it must agree (refused
        // before connecting; Node fails one too long after sending it,
        // and waits forever on one too short).
        match (&request.body, request.content_length) {
            (OutBody::Stream(_), _) | (_, None) => {}
            (OutBody::None, Some(_)) => request.content_length = None,
            (OutBody::Bytes(bytes), Some(declared)) => {
                if bytes.len() as u64 != declared {
                    let error = FetchError::LengthMismatch;
                    self.shared.counters.fetch_failed(error.reason());
                    return Err(error);
                }
                request.content_length = None;
            }
        }
        let (head_tx, head) = oneshot::channel();
        let (body_tx, body) = mpsc::channel(1);
        let shared = self.shared.clone();
        let runtime = self.runtime.as_ref().expect("runtime lives until drop");
        let task = runtime.spawn(async move { shared.run(request, head_tx, body_tx).await });
        Ok(FetchTask {
            head,
            body,
            abort: task.abort_handle(),
        })
    }
}

fn header_map(headers: &[(String, String)]) -> Result<HeaderMap, FetchError> {
    // http's map holds at most 24,576 entries, and `with_capacity`, `append`
    // and the inserts after this one (Content-Length, reqwest's defaults)
    // panic past it: refuse well before, with room for those.
    const MAX_REQUEST_HEADERS: usize = 16_384;
    let too_many = || FetchError::Invalid("too many request headers".into());
    if headers.len() > MAX_REQUEST_HEADERS {
        return Err(too_many());
    }
    let mut map = HeaderMap::try_with_capacity(headers.len()).map_err(|_| too_many())?;
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| FetchError::Invalid(format!("invalid header name '{name}'")))?;
        if forbidden_request_header(name.as_str()) || name == "content-length" {
            return Err(FetchError::Invalid(format!(
                "the '{name}' header cannot be set"
            )));
        }
        // Header values are byte strings (Latin-1); JavaScript checks this
        // too, but nothing is truncated here either.
        let bytes: Vec<u8> = value
            .chars()
            .map(|c| u8::try_from(u32::from(c)))
            .collect::<Result<_, _>>()
            .map_err(|_| {
                FetchError::Invalid(format!("the '{name}' header value is not a byte string"))
            })?;
        let value = HeaderValue::from_bytes(&bytes)
            .map_err(|_| FetchError::Invalid(format!("invalid value for header '{name}'")))?;
        map.try_append(name, value).map_err(|_| too_many())?;
    }
    Ok(map)
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.origin() == b.origin()
}

impl Shared {
    async fn run(
        self: Arc<Self>,
        request: FetchRequest,
        head_tx: oneshot::Sender<Result<FetchHead, FetchError>>,
        body_tx: mpsc::Sender<BodyItem>,
    ) {
        let started = Instant::now();
        let response = tokio::time::timeout(self.limits.headers_timeout, self.send(request))
            .await
            .unwrap_or(Err(FetchError::HeadersTimeout));
        let (response, redirected) = match response {
            Ok(response) => response,
            Err(error) => {
                self.counters.fetch_failed(error.reason());
                let _ = head_tx.send(Err(error));
                return;
            }
        };
        self.counters.observe_fetch(started.elapsed());
        let limit = self.limits.max_response_bytes;
        if response.content_length().is_some_and(|len| len > limit) {
            let error = FetchError::TooLarge(limit);
            self.counters.fetch_failed(error.reason());
            let _ = head_tx.send(Err(error));
            return;
        }
        let status = response.status();
        let status_text = response
            .extensions()
            .get::<hyper::ext::ReasonPhrase>()
            .map(|reason| latin1(reason.as_bytes()))
            .unwrap_or_else(|| status.canonical_reason().unwrap_or("").to_owned());
        let head = FetchHead {
            status: status.as_u16(),
            status_text,
            headers: response
                .headers()
                .iter()
                .map(|(n, v)| (n.as_str().to_owned(), latin1(v.as_bytes())))
                .collect(),
            url: response.url().to_string(),
            redirected,
        };
        if head_tx.send(Ok(head)).is_err() {
            return;
        }
        let mut response = response;
        let mut total: u64 = 0;
        loop {
            let item =
                match tokio::time::timeout(self.limits.body_idle_timeout, response.chunk()).await {
                    Err(_) => BodyItem::Error(FetchError::BodyTimeout),
                    Ok(Err(error)) => BodyItem::Error(FetchError::from_reqwest(error)),
                    Ok(Ok(None)) => BodyItem::End,
                    Ok(Ok(Some(chunk))) => {
                        total += chunk.len() as u64;
                        if total > limit {
                            BodyItem::Error(FetchError::TooLarge(limit))
                        } else {
                            BodyItem::Chunk(chunk)
                        }
                    }
                };
            let last = !matches!(item, BodyItem::Chunk(_));
            if let BodyItem::Error(error) = &item {
                self.counters.fetch_failed(error.reason());
            }
            // Waits while JavaScript is not reading: backpressure reaches
            // the socket, and nothing is buffered beyond one chunk.
            if body_tx.send(item).await.is_err() || last {
                return;
            }
        }
    }

    /// Sends the request, following redirects as `request.redirect` says.
    /// Returns the final response and whether a redirect was followed.
    async fn send(&self, request: FetchRequest) -> Result<(reqwest::Response, bool), FetchError> {
        let FetchRequest {
            mut method,
            mut url,
            headers,
            mut body,
            redirect,
            content_length,
        } = request;
        let mut headers = header_map(&headers)?;
        if let (OutBody::Stream(_), Some(declared)) = (&body, content_length) {
            // hyper frames the body with it instead of chunked.
            headers.insert(reqwest::header::CONTENT_LENGTH, HeaderValue::from(declared));
        }
        let mut redirected = false;
        let mut streamed = false;
        for hop in 0..=MAX_REDIRECTS {
            self.policy.check_url(&url).map_err(FetchError::Denied)?;
            let mut builder = self
                .client
                .request(method.clone(), url.clone())
                .headers(headers.clone());
            match std::mem::replace(&mut body, OutBody::None) {
                OutBody::None => {}
                OutBody::Bytes(bytes) => {
                    builder = builder.body(bytes.clone());
                    body = OutBody::Bytes(bytes);
                }
                OutBody::Stream(mut upload) if content_length == Some(0) => {
                    // hyper sends no body and never reads it: it must be
                    // empty, which only its end shows.
                    streamed = true;
                    loop {
                        match upload.next().await {
                            Ok(None) => break,
                            Ok(Some(chunk)) if chunk.is_empty() => {}
                            Ok(Some(_)) => return Err(FetchError::LengthMismatch),
                            Err(Abandoned) => {
                                return Err(FetchError::Network(Abandoned.to_string()));
                            }
                        }
                    }
                    builder = builder.body(Bytes::new());
                }
                OutBody::Stream(upload) => {
                    streamed = true;
                    let stream = declared_length(upload, content_length);
                    builder = builder.body(reqwest::Body::wrap_stream(stream));
                }
            }
            let response = builder.send().await.map_err(FetchError::from_reqwest)?;
            let status = response.status().as_u16();
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Ok((response, redirected));
            }
            let location = match redirect {
                RedirectMode::Manual => return Ok((response, redirected)),
                RedirectMode::Error => {
                    return Err(FetchError::Redirect(
                        "unexpected redirect (redirect mode is 'error')".to_owned(),
                    ));
                }
                RedirectMode::Follow => {
                    match response.headers().get(reqwest::header::LOCATION) {
                        // A redirect without a location is the response.
                        None => return Ok((response, redirected)),
                        Some(location) => latin1(location.as_bytes()),
                    }
                }
            };
            let next = url
                .join(&location)
                .map_err(|_| FetchError::Redirect("invalid redirect location".to_owned()))?;
            if hop == MAX_REDIRECTS {
                return Err(FetchError::Redirect("too many redirects".to_owned()));
            }
            drop(response);
            let to_get = (status == 303 && method != reqwest::Method::HEAD)
                || (matches!(status, 301 | 302) && method == reqwest::Method::POST);
            if to_get {
                method = reqwest::Method::GET;
                body = OutBody::None;
                streamed = false;
                for name in [
                    "content-encoding",
                    "content-language",
                    "content-location",
                    "content-type",
                    "content-length",
                ] {
                    headers.remove(name);
                }
            } else if streamed {
                return Err(FetchError::Redirect(
                    "cannot follow a redirect with a streamed request body".to_owned(),
                ));
            }
            if !same_origin(&url, &next) {
                for name in ["authorization", "proxy-authorization", "cookie"] {
                    headers.remove(name);
                }
            }
            url = next;
            redirected = true;
        }
        unreachable!("the loop returns by MAX_REDIRECTS")
    }
}

// ---------------------------------------------------------------------------
// External rewrites
// ---------------------------------------------------------------------------

/// A request NextRS forwards to another origin for an external rewrite
/// (`next.config` rewrites or `NextResponse.rewrite()` to an absolute URL).
pub struct UpstreamRequest {
    pub method: reqwest::Method,
    pub url: Url,
    /// Sent as given; the caller has removed hop-by-hop and internal
    /// headers. `Host` comes from the URL.
    pub headers: HeaderMap,
    pub body: UpstreamBody,
    /// Decode `Content-Encoding` (gzip, br, deflate) as Next's image
    /// optimizer does. External rewrites pass the upstream's bytes through
    /// unchanged (`false`).
    pub decompress: bool,
}

pub enum UpstreamBody {
    Empty,
    Bytes(Bytes),
    /// The client's body, chunk by chunk (sent with the client's
    /// `Content-Length` when the headers carry one, else chunked). An error
    /// item aborts the upstream request instead of ending its body.
    Stream(mpsc::Receiver<Result<Bytes, std::io::Error>>),
}

/// The upstream's response head and a body that ends the upstream request
/// when dropped (a client that disconnects aborts it).
pub struct UpstreamResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: UpstreamBodyStream,
}

/// Why an external rewrite could not be forwarded.
#[derive(Debug, Clone)]
pub struct UpstreamError(FetchError);

impl UpstreamError {
    /// The network policy refused the destination (scheme, host, port, or
    /// the address it resolved to).
    pub fn is_denied(&self) -> bool {
        matches!(self.0, FetchError::Denied(_))
    }

    /// Node/undici-style code, as for `fetch`.
    pub fn code(&self) -> &'static str {
        self.0.code()
    }
}

impl fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for UpstreamError {}

/// Response body chunks of a forwarded request.
pub struct UpstreamBodyStream {
    rx: mpsc::Receiver<Result<Bytes, UpstreamError>>,
    task: tokio::task::AbortHandle,
}

impl Drop for UpstreamBodyStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl futures_util::Stream for UpstreamBodyStream {
    type Item = Result<Bytes, UpstreamError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

/// Aborts the upstream task unless disarmed (the head was delivered and the
/// body stream owns the task from then on).
struct AbortOnDrop(Option<tokio::task::AbortHandle>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

/// Forwards external rewrites under the process's network policy: the same
/// allowlist, address classes and resolver as `fetch` (the resolver checks
/// every address a connection uses), on the same network runtime. Redirects
/// are never followed: the upstream's 3xx goes back to the client, as next
/// start's proxy returns it.
#[derive(Clone)]
pub struct Upstream {
    net: Arc<NetClient>,
}

impl Upstream {
    pub(crate) fn new(net: Arc<NetClient>) -> Self {
        Self { net }
    }

    /// A client of its own under `config` (same allowlist, address checks
    /// and resolver as `fetch`), for requests NextRS makes without
    /// JavaScript: remote images.
    pub fn standalone(config: &NetworkConfig) -> Result<Self, String> {
        Ok(Self::new(Arc::new(NetClient::new(
            config,
            Arc::new(Counters::default()),
        )?)))
    }

    /// The policy's verdict on a destination before any connection
    /// (scheme, credentials, allowlist, IP literals).
    pub fn check(&self, url: &Url) -> Result<(), Denied> {
        self.net.shared.policy.check_url(url)
    }

    /// Sends the request and waits for the response head (bounded by
    /// `--net-timeout`); body chunks then wait at most `--net-body-timeout`
    /// each. Dropping the future or the body aborts the upstream request.
    pub async fn send(&self, request: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        let shared = self.net.shared.clone();
        metrics::add(&shared.counters.upstream_requests, 1);
        if let Err(denied) = shared.policy.check_url(&request.url) {
            let error = FetchError::Denied(denied);
            shared.counters.upstream_failed(error.reason());
            return Err(UpstreamError(error));
        }
        let (head_tx, head_rx) = oneshot::channel();
        let (body_tx, body_rx) = mpsc::channel(1);
        let runtime = self.net.runtime.as_ref().expect("runtime lives until drop");
        let task = runtime.spawn(async move { shared.forward(request, head_tx, body_tx).await });
        let mut guard = AbortOnDrop(Some(task.abort_handle()));
        match head_rx.await {
            Ok(Ok((status, headers))) => {
                let task = guard.0.take().expect("armed");
                Ok(UpstreamResponse {
                    status,
                    headers,
                    body: UpstreamBodyStream { rx: body_rx, task },
                })
            }
            Ok(Err(error)) => Err(UpstreamError(error)),
            Err(_) => Err(UpstreamError(FetchError::Network(
                "the network runtime stopped".to_owned(),
            ))),
        }
    }
}

impl Shared {
    async fn forward(
        self: Arc<Self>,
        request: UpstreamRequest,
        head_tx: oneshot::Sender<Result<(u16, HeaderMap), FetchError>>,
        body_tx: mpsc::Sender<Result<Bytes, UpstreamError>>,
    ) {
        struct InFlight<'a>(&'a Counters);
        impl Drop for InFlight<'_> {
            fn drop(&mut self) {
                self.0
                    .upstream_in_flight
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        metrics::add(&self.counters.upstream_in_flight, 1);
        let _in_flight = InFlight(&self.counters);
        let UpstreamRequest {
            method,
            url,
            headers,
            body,
            decompress,
        } = request;
        let client = if decompress {
            &self.client
        } else {
            &self.raw_client
        };
        let mut builder = client.request(method, url).headers(headers);
        match body {
            UpstreamBody::Empty => {}
            UpstreamBody::Bytes(bytes) => builder = builder.body(bytes),
            UpstreamBody::Stream(chunks) => {
                let stream = futures_util::stream::unfold(chunks, |mut chunks| async move {
                    chunks.recv().await.map(|item| (item, chunks))
                });
                builder = builder.body(reqwest::Body::wrap_stream(stream));
            }
        }
        let sent = match tokio::time::timeout(self.limits.headers_timeout, builder.send()).await {
            Err(_) => Err(FetchError::HeadersTimeout),
            Ok(result) => result.map_err(FetchError::from_reqwest),
        };
        let mut response = match sent {
            Ok(response) => response,
            Err(error) => {
                self.counters.upstream_failed(error.reason());
                let _ = head_tx.send(Err(error));
                return;
            }
        };
        let head = (response.status().as_u16(), response.headers().clone());
        if head_tx.send(Ok(head)).is_err() {
            return;
        }
        loop {
            let item =
                match tokio::time::timeout(self.limits.body_idle_timeout, response.chunk()).await {
                    Err(_) => Err(FetchError::BodyTimeout),
                    Ok(Err(error)) => Err(FetchError::from_reqwest(error)),
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(chunk))) => Ok(chunk),
                };
            let failed = item.is_err();
            if let Err(error) = &item {
                self.counters.upstream_failed(error.reason());
            }
            // Waits while the client is not reading: backpressure reaches
            // the upstream socket, and nothing is buffered beyond one chunk.
            if body_tx.send(item.map_err(UpstreamError)).await.is_err() || failed {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(allow: &[&str], addrs: &[&str]) -> NetworkPolicy {
        NetworkPolicy {
            allow: allow.iter().map(|r| r.parse().unwrap()).collect(),
            allow_addrs: addrs.iter().map(|r| r.parse().unwrap()).collect(),
        }
    }

    fn check(policy: &NetworkPolicy, url: &str) -> Result<(), Denied> {
        policy.check_url(&Url::parse(url).unwrap())
    }

    #[test]
    fn content_lengths_parse_strictly() {
        for (value, expected) in [
            ("0", 0),
            ("11", 11),
            ("011", 11),
            ("11, 11", 11),
            ("11,11", 11),
            ("18446744073709551615", u64::MAX),
        ] {
            assert_eq!(parse_content_length(value).unwrap(), expected, "{value}");
        }
        for value in [
            "",
            " ",
            "abc",
            "11abc",
            "-1",
            "+1",
            "1e3",
            "1.0",
            "0x10",
            "11, 12",
            "11,",
            ",11",
            "18446744073709551616",
        ] {
            assert!(
                matches!(
                    parse_content_length(value),
                    Err(FetchError::InvalidContentLength)
                ),
                "{value:?}"
            );
        }
        assert_eq!(
            FetchError::InvalidContentLength.to_js(),
            "UND_ERR_INVALID_ARG: invalid content-length header"
        );
    }

    /// Feeds `chunks` through [`declared_length`] as a body JavaScript
    /// ended; returns what it yields: the chunk lengths, then whether it
    /// ended with a mismatch.
    async fn guarded(chunks: &[usize], declared: Option<u64>) -> (Vec<usize>, bool) {
        let (sizes, error) = guard(chunks, declared, true).await;
        assert!(error.is_none_or(|e| e == "mismatch"), "{error:?}");
        (sizes, error.is_some())
    }

    /// The same, for a body JavaScript `finished` or abandoned; the error
    /// that ends the stream, if any: "mismatch" or "abandoned".
    async fn guard(
        chunks: &[usize],
        declared: Option<u64>,
        finished: bool,
    ) -> (Vec<usize>, Option<&'static str>) {
        use futures_util::StreamExt;
        let (tx, rx) = mpsc::channel(chunks.len().max(1));
        for &len in chunks {
            tx.send(Bytes::from(vec![b'x'; len])).await.unwrap();
        }
        let upload = Upload {
            chunks: rx,
            finished: Arc::new(std::sync::atomic::AtomicBool::new(finished)),
        };
        drop(tx);
        let items: Vec<_> = declared_length(upload, declared).collect().await;
        let mut sizes = Vec::new();
        let mut error = None;
        for (i, item) in items.iter().enumerate() {
            match item {
                Ok(chunk) => sizes.push(chunk.len()),
                Err(e) => {
                    assert_eq!(i, items.len() - 1, "an error ends the stream");
                    let inner = e.get_ref().expect("a typed error");
                    error = Some(if inner.is::<LengthMismatch>() {
                        "mismatch"
                    } else if inner.is::<Abandoned>() {
                        "abandoned"
                    } else {
                        panic!("unexpected error {e}")
                    });
                }
            }
        }
        (sizes, error)
    }

    /// The Rust backstop behind JavaScript's header handling: a `Host`,
    /// `Content-Length` or framing header that reaches the network task
    /// (JavaScript drops `host` and passes the length separately) is
    /// refused in any casing, so the wire carries only the URL's authority
    /// and the framing NextRS sets.
    #[test]
    fn host_length_and_framing_headers_never_reach_the_request() {
        for name in [
            "host",
            "Host",
            "HOST",
            "content-length",
            "Content-Length",
            "transfer-encoding",
            "connection",
        ] {
            let headers = vec![(name.to_owned(), "x".to_owned())];
            assert!(
                matches!(header_map(&headers), Err(FetchError::Invalid(_))),
                "{name}"
            );
        }
        // Pseudo-headers and names with spaces are not header names.
        for name in [":authority", "x y"] {
            let headers = vec![(name.to_owned(), "x".to_owned())];
            assert!(header_map(&headers).is_err(), "{name}");
        }
        let ok = vec![("x-trace".to_owned(), "1".to_owned())];
        assert_eq!(header_map(&ok).unwrap().len(), 1);
        // More headers than the limit (and than http's map holds, 24,576):
        // an error, not a panic, also at http's own boundary.
        for count in [16_385, 24_576, 40_000] {
            let many: Vec<_> = (0..count)
                .map(|i| (format!("x-{i}"), "1".to_owned()))
                .collect();
            assert!(
                matches!(header_map(&many), Err(FetchError::Invalid(_))),
                "{count}"
            );
        }
        let limit: Vec<_> = (0..16_384)
            .map(|i| (format!("x-{i}"), "1".to_owned()))
            .collect();
        assert_eq!(header_map(&limit).unwrap().len(), 16_384);
    }

    /// A body whose channel closed without JavaScript ending it (the fetch
    /// was aborted, its source failed) must not end: for a chunked body
    /// hyper would write the terminating chunk, and the upstream would see
    /// a truncated upload as a complete request.
    #[tokio::test]
    async fn an_abandoned_body_fails_instead_of_ending() {
        assert_eq!(guard(&[6], None, false).await, (vec![6], Some("abandoned")));
        assert_eq!(guard(&[], None, false).await, (vec![], Some("abandoned")));
        // With a declared length, also when every declared byte was
        // written: the look-ahead sees the abandonment, not an end.
        assert_eq!(
            guard(&[6], Some(6), false).await,
            (vec![], Some("abandoned"))
        );
        assert_eq!(
            guard(&[6], Some(11), false).await,
            (vec![6], Some("abandoned"))
        );
        // Ended by JavaScript: complete.
        assert_eq!(guard(&[6, 5], None, true).await, (vec![6, 5], None));
    }

    #[tokio::test]
    async fn streamed_bodies_never_pass_their_declared_length() {
        // Undeclared: passed through.
        assert_eq!(guarded(&[6, 5], None).await, (vec![6, 5], false));
        // Exact.
        assert_eq!(guarded(&[6, 5], Some(11)).await, (vec![6, 5], false));
        assert_eq!(guarded(&[], Some(0)).await, (vec![], false));
        // Empty chunks after the last bytes are consumed by the look-ahead.
        assert_eq!(guarded(&[0, 3, 0], Some(3)).await, (vec![0, 3], false));
        assert_eq!(guarded(&[6, 5, 0, 0], Some(11)).await, (vec![6, 5], false));
        // Too long: the chunk that would cross the length is never yielded,
        // nor the one that reaches it when more follows (hyper would stop
        // reading there and drop the rest silently).
        assert_eq!(guarded(&[6, 5], Some(5)).await, (vec![], true));
        assert_eq!(guarded(&[6, 5], Some(10)).await, (vec![6], true));
        assert_eq!(guarded(&[6, 5, 1], Some(11)).await, (vec![6], true));
        assert_eq!(guarded(&[6, 5, 0, 1], Some(11)).await, (vec![6], true));
        assert_eq!(guarded(&[11, 1], Some(11)).await, (vec![], true));
        // Too short: everything is yielded, then the error instead of the end.
        assert_eq!(guarded(&[6, 5], Some(20)).await, (vec![6, 5], true));
        assert_eq!(guarded(&[], Some(1)).await, (vec![], true));
    }

    #[test]
    fn rules_parse_with_secure_defaults() {
        let rule: AllowRule = "api.example.com".parse().unwrap();
        assert_eq!(rule.to_string(), "https://api.example.com:443");
        let rule: AllowRule = "http://API.Example.com:8080".parse().unwrap();
        assert_eq!(rule.to_string(), "http://api.example.com:8080");
        let rule: AllowRule = "*.example.com".parse().unwrap();
        assert_eq!(rule.to_string(), "https://*.example.com:443");
        let rule: AllowRule = "[::1]:4000".parse().unwrap();
        assert_eq!(rule.to_string(), "https://[::1]:4000");
        for bad in [
            "ftp://example.com",
            "https://user:pw@example.com",
            "https://example.com/path",
            "https://example.com?q",
            "*.com",
            "*",
            "",
        ] {
            assert!(bad.parse::<AllowRule>().is_err(), "{bad}");
        }
    }

    #[test]
    fn tcp_rules_need_a_port_and_allow_only_sockets() {
        let rule: AllowRule = "tcp://db.internal:5432".parse().unwrap();
        assert_eq!(rule.to_string(), "tcp://db.internal:5432");
        assert_eq!(rule.scheme(), Scheme::Tcp);
        let rule: AllowRule = "tcp://[2001:db8::7]:5432".parse().unwrap();
        assert_eq!(rule.to_string(), "tcp://[2001:db8::7]:5432");
        let rule: AllowRule = "tcp://*.cache.example.net:6379".parse().unwrap();
        assert_eq!(rule.to_string(), "tcp://*.cache.example.net:6379");
        // Port 80 stays explicit: tcp has no default port to elide.
        let rule: AllowRule = "tcp://Example.COM:80".parse().unwrap();
        assert_eq!(rule.to_string(), "tcp://example.com:80");
        let rule: AllowRule = "TCP://db.internal:5432".parse().unwrap();
        assert_eq!(rule.to_string(), "tcp://db.internal:5432");
        // Numeric IPv4 forms normalise as URL hosts do.
        let rule: AllowRule = "tcp://2130706433:6379".parse().unwrap();
        assert_eq!(rule.to_string(), "tcp://127.0.0.1:6379");
        for bad in [
            "tcp://db.internal",
            "tcp://db.internal:",
            "tcp://db.internal:0",
            "tcp://db.internal:65536",
            "tcp://db.internal:5432/db",
            "tcp://user@db.internal:5432",
            "tcp://[::1]",
            "tcp://*.com:5432",
            "tcp://:5432",
            "tcp://db.internal:5432?x",
        ] {
            assert!(bad.parse::<AllowRule>().is_err(), "{bad}");
        }

        // A tcp rule allows sockets to exactly that host and port, and
        // never a request; an http(s) rule never allows a socket.
        let p = policy(
            &[
                "tcp://db.internal:5432",
                "api.example.com",
                "tcp://*.cache.example.net:6379",
            ],
            &[],
        );
        assert!(p.allows_sockets());
        assert!(!policy(&["api.example.com"], &[]).allows_sockets());
        assert!(p.check_tcp("db.internal", 5432).is_ok());
        assert!(p.check_tcp("DB.INTERNAL.", 5432).is_ok());
        assert!(p.check_tcp("a.cache.example.net", 6379).is_ok());
        for (host, port) in [
            ("db.internal", 5433),
            ("api.example.com", 443),
            ("cache.example.net", 6379),
            ("x.db.internal", 5432),
        ] {
            assert!(
                matches!(p.check_tcp(host, port), Err(Denied::NotAllowed(_))),
                "{host}:{port}"
            );
        }
        assert!(matches!(
            check(&p, "https://db.internal:5432/"),
            Err(Denied::NotAllowed(_))
        ));
        assert!(matches!(
            check(&p, "http://db.internal:5432/"),
            Err(Denied::NotAllowed(_))
        ));
        assert_eq!(p.check_tcp("", 5432), Err(Denied::NoHost));
        assert_eq!(p.check_tcp("db internal", 5432), Err(Denied::NoHost));
    }

    #[test]
    fn tcp_ip_literals_are_checked_as_addresses() {
        // Listing a loopback address by name allows the rule match, but the
        // address itself needs --net-allow-addr, in every spelling.
        let p = policy(
            &[
                "tcp://127.0.0.1:6379",
                "tcp://[::1]:6379",
                "tcp://169.254.169.254:80",
            ],
            &[],
        );
        for host in ["127.0.0.1", "2130706433", "0x7f.0.0.1", "0177.0.0.1"] {
            assert!(
                matches!(
                    p.check_tcp(host, 6379),
                    Err(Denied::Address {
                        class: "loopback",
                        ..
                    })
                ),
                "{host}: {:?}",
                p.check_tcp(host, 6379)
            );
        }
        // An IPv4-mapped IPv6 literal is another host than the IPv4 rule
        // names (as for http rules); listed as such, it is judged by the
        // embedded address.
        assert!(matches!(
            p.check_tcp("::ffff:127.0.0.1", 6379),
            Err(Denied::NotAllowed(_))
        ));
        let mapped = policy(&["tcp://[::ffff:127.0.0.1]:6379"], &[]);
        for host in ["::ffff:127.0.0.1", "[::ffff:127.0.0.1]"] {
            assert!(
                matches!(
                    mapped.check_tcp(host, 6379),
                    Err(Denied::Address {
                        class: "loopback",
                        ..
                    })
                ),
                "{host}: {:?}",
                mapped.check_tcp(host, 6379)
            );
        }
        assert!(matches!(
            p.check_tcp("::1", 6379),
            Err(Denied::Address {
                class: "loopback",
                ..
            })
        ));
        assert!(matches!(
            p.check_tcp("[::1]", 6379),
            Err(Denied::Address {
                class: "loopback",
                ..
            })
        ));
        assert!(matches!(
            p.check_tcp("169.254.169.254", 80),
            Err(Denied::Address {
                class: "link-local",
                ..
            })
        ));
        let p = policy(
            &["tcp://127.0.0.1:6379", "tcp://[::1]:6379"],
            &["127.0.0.0/8", "::1"],
        );
        assert_eq!(
            p.check_tcp("127.0.0.1", 6379),
            Ok(Host::Ipv4(Ipv4Addr::LOCALHOST))
        );
        assert_eq!(
            p.check_tcp("::1", 6379),
            Ok(Host::Ipv6(Ipv6Addr::LOCALHOST))
        );
        // Unlisted literals are refused before the address check.
        assert!(matches!(
            p.check_tcp("127.0.0.2", 6379),
            Err(Denied::NotAllowed(_))
        ));
        assert!(matches!(
            p.check_tcp("0.0.0.0", 6379),
            Err(Denied::NotAllowed(_))
        ));
    }

    #[test]
    fn lookups_are_allowed_only_for_listed_hosts() {
        let p = policy(
            &[
                "tcp://db.internal:5432",
                "api.example.com",
                "*.cdn.example.net",
            ],
            &[],
        );
        assert!(p.check_lookup("db.internal").is_ok());
        assert!(p.check_lookup("api.example.com").is_ok());
        assert!(p.check_lookup("a.cdn.example.net").is_ok());
        for host in [
            "evil.example",
            "cdn.example.net",
            "sub.db.internal",
            "",
            "not a host",
        ] {
            assert!(p.check_lookup(host).is_err(), "{host}");
        }
    }

    #[test]
    fn tls_insecure_destinations_must_be_covered_tcp_rules() {
        let mut config = NetworkConfig {
            policy: policy(
                &[
                    "tcp://db.internal:5432",
                    "tcp://*.db.example:5432",
                    "api.example.com",
                ],
                &[],
            ),
            ..NetworkConfig::default()
        };
        assert!(
            config
                .add_tls_insecure("tcp://db.internal:5432".parse().unwrap())
                .is_ok()
        );
        assert!(
            config
                .add_tls_insecure("tcp://db.internal:5432".parse().unwrap())
                .is_ok()
        );
        assert_eq!(config.tls_insecure.len(), 1);
        // A concrete host under a wildcard rule is covered; the wildcard
        // itself too.
        assert!(
            config
                .add_tls_insecure("tcp://a.db.example:5432".parse().unwrap())
                .is_ok()
        );
        assert!(
            config
                .add_tls_insecure("tcp://*.db.example:5432".parse().unwrap())
                .is_ok()
        );
        assert!(
            config
                .add_tls_insecure("tcp://db.example:5432".parse().unwrap())
                .is_err()
        );
        assert!(
            config
                .add_tls_insecure("tcp://db.internal:5433".parse().unwrap())
                .is_err()
        );
        assert!(
            config
                .add_tls_insecure("tcp://api.example.com:443".parse().unwrap())
                .is_err()
        );
        assert!(
            config
                .add_tls_insecure("api.example.com".parse().unwrap())
                .is_err()
        );
    }

    #[test]
    fn default_policy_denies_everything() {
        let policy = NetworkPolicy::default();
        assert!(matches!(
            check(&policy, "https://example.com/"),
            Err(Denied::NotAllowed(_))
        ));
    }

    #[test]
    fn allowlist_matches_scheme_host_and_port_exactly() {
        let p = policy(&["api.example.com", "*.cdn.example.net"], &[]);
        assert!(check(&p, "https://api.example.com/v1?x=1").is_ok());
        assert!(check(&p, "https://API.EXAMPLE.COM./v1").is_ok());
        assert!(check(&p, "https://a.cdn.example.net/").is_ok());
        assert!(check(&p, "https://a.b.cdn.example.net/").is_ok());
        for denied in [
            "http://api.example.com/",       // scheme
            "https://api.example.com:8443/", // port
            "https://example.com/",          // parent
            "https://evilapi.example.com/",  // suffix without a dot boundary
            "https://api.example.com.evil.net/",
            "https://cdn.example.net/", // wildcard is strict subdomains
            "https://xcdn.example.net/",
        ] {
            assert!(
                matches!(check(&p, denied), Err(Denied::NotAllowed(_))),
                "{denied}"
            );
        }
    }

    #[test]
    fn urls_with_other_schemes_or_credentials_are_denied() {
        let p = policy(&["api.example.com"], &[]);
        assert!(matches!(
            check(&p, "file:///etc/passwd"),
            Err(Denied::Scheme(_))
        ));
        assert!(matches!(
            check(&p, "data:text/plain,x"),
            Err(Denied::Scheme(_))
        ));
        assert_eq!(
            check(&p, "https://user:pass@api.example.com/"),
            Err(Denied::Credentials)
        );
    }

    #[test]
    fn ip_literals_are_normalized_before_the_address_check() {
        // Allowing a loopback host by name is not enough: its address must
        // be allowed too.
        let p = policy(&["http://127.0.0.1", "http://[::1]"], &[]);
        for url in [
            "http://127.0.0.1/",
            "http://2130706433/", // decimal
            "http://0x7f.0.0.1/", // hex
            "http://0177.0.0.1/", // octal
            "http://127.1/",      // short form
            "http://[::1]/",
        ] {
            assert!(
                matches!(check(&p, url), Err(Denied::Address { .. })),
                "{url}"
            );
        }
        let p = policy(&["http://127.0.0.1:4000"], &["127.0.0.1"]);
        assert!(check(&p, "http://127.0.0.1:4000/").is_ok());
        assert!(check(&p, "http://2130706433:4000/").is_ok());
    }

    #[test]
    fn non_public_addresses_are_classified() {
        let cases = [
            ("127.0.0.1", Some("loopback")),
            ("10.1.2.3", Some("private")),
            ("172.16.0.1", Some("private")),
            ("172.31.255.255", Some("private")),
            ("192.168.1.1", Some("private")),
            ("169.254.169.254", Some("link-local")),
            ("100.100.100.200", Some("shared address space")),
            ("0.0.0.0", Some("unspecified")),
            ("192.0.0.192", Some("IETF protocol assignment")),
            ("224.0.0.1", Some("multicast")),
            ("255.255.255.255", Some("reserved")),
            ("198.18.0.1", Some("benchmarking")),
            ("::1", Some("loopback")),
            ("::", Some("unspecified")),
            ("::ffff:127.0.0.1", Some("loopback")),
            ("::ffff:169.254.169.254", Some("link-local")),
            ("fd00:ec2::254", Some("unique local")),
            ("fe80::1", Some("link-local")),
            ("ff02::1", Some("multicast")),
            ("64:ff9b::a00:1", Some("private")),
            ("2001::1", Some("IETF protocol assignment")),
            ("2001:db8::1", Some("documentation")),
            ("2002:7f00:1::", Some("6to4")),
            ("::127.0.0.1", Some("not global unicast")),
            ("8.8.8.8", None),
            ("172.32.0.1", None),
            ("1.1.1.1", None),
            ("::ffff:8.8.8.8", None),
            ("64:ff9b::808:808", None),
            ("2606:4700:4700::1111", None),
        ];
        for (addr, expected) in cases {
            assert_eq!(non_public(addr.parse().unwrap()), expected, "{addr}");
        }
    }

    #[test]
    fn allowed_ranges_admit_only_their_addresses() {
        let p = policy(&[], &["10.0.0.0/8", "::1"]);
        assert!(p.check_addr("10.9.8.7".parse().unwrap()).is_ok());
        assert!(p.check_addr("::ffff:10.9.8.7".parse().unwrap()).is_ok());
        assert!(p.check_addr("::1".parse().unwrap()).is_ok());
        assert!(p.check_addr("11.0.0.1".parse().unwrap()).is_ok()); // public
        assert!(p.check_addr("127.0.0.1".parse().unwrap()).is_err());
        assert!(p.check_addr("169.254.169.254".parse().unwrap()).is_err());
        assert!("0.0.0.0/0".parse::<AddrRange>().is_err());
        assert!("10.0.0.0/33".parse::<AddrRange>().is_err());
        assert!("example.com".parse::<AddrRange>().is_err());
    }

    /// A minimal HTTP/1.1 server answering every request with
    /// `Connection: close`, so each fetch opens (and resolves) anew.
    async fn closing_server() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = socket.read(&mut buf).await;
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                        )
                        .await;
                });
            }
        });
        (port, accepted)
    }

    /// Answers lookups from a script, one answer per call (the last one
    /// repeats).
    fn scripted(answers: Vec<Vec<&'static str>>) -> Lookup {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Arc::new(move |_host| {
            let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let answer = answers[n.min(answers.len() - 1)]
                .iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), 0))
                .collect();
            Box::pin(async move { Ok(answer) })
        })
    }

    async fn fetch_once(client: &NetClient, url: &str) -> Result<u16, FetchError> {
        let task = client.start(FetchRequest {
            method: reqwest::Method::GET,
            url: Url::parse(url).unwrap(),
            headers: Vec::new(),
            body: OutBody::None,
            redirect: RedirectMode::Follow,
            content_length: None,
        })?;
        task.head.await.unwrap().map(|head| head.status)
    }

    fn client(port: u16, lookup: Lookup) -> NetClient {
        let config = NetworkConfig {
            policy: NetworkPolicy {
                allow: vec![format!("http://rebind.test:{port}").parse().unwrap()],
                // Stands in for "public": the only address the answer may hold.
                allow_addrs: vec!["127.0.0.1".parse().unwrap()],
            },
            limits: NetworkLimits::default(),
            ..NetworkConfig::default()
        };
        NetClient::with_lookup(&config, Arc::new(Counters::default()), lookup).unwrap()
    }

    async fn forward_once(upstream: &Upstream, url: &str) -> Result<u16, UpstreamError> {
        let response = upstream
            .send(UpstreamRequest {
                method: reqwest::Method::GET,
                url: url.parse().unwrap(),
                headers: HeaderMap::new(),
                body: UpstreamBody::Empty,
                decompress: false,
            })
            .await?;
        let status = response.status;
        use futures_util::StreamExt;
        let mut body = response.body;
        while body.next().await.is_some() {}
        Ok(status)
    }

    /// External rewrites go through the same resolver as fetch: a second
    /// answer that points at the metadata address is refused, and never
    /// becomes a connection.
    #[tokio::test(flavor = "multi_thread")]
    async fn external_rewrites_use_the_policy_resolver() {
        let (port, accepted) = closing_server().await;
        let upstream = Upstream::new(Arc::new(client(
            port,
            scripted(vec![vec!["127.0.0.1"], vec!["169.254.169.254"]]),
        )));
        let url = format!("http://rebind.test:{port}/x");
        assert_eq!(forward_once(&upstream, &url).await.unwrap(), 200);
        let error = forward_once(&upstream, &url).await.unwrap_err();
        assert!(error.is_denied(), "{error:?}");
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// The URL check runs before any lookup: other origins, credentials,
    /// other schemes and disguised literals are refused without a
    /// connection.
    #[tokio::test(flavor = "multi_thread")]
    async fn external_rewrites_refuse_unlisted_destinations_before_connecting() {
        let (port, accepted) = closing_server().await;
        let upstream = Upstream::new(Arc::new(client(port, scripted(vec![vec!["127.0.0.1"]]))));
        for url in [
            format!("http://other.test:{port}/"),
            format!("http://rebind.test:{}/", port + 1),
            format!("https://rebind.test:{port}/"),
            format!("http://user:pw@rebind.test:{port}/"),
            "http://169.254.169.254/latest/meta-data/".to_owned(),
            "http://2130706433/".to_owned(),
            "http://[::ffff:127.0.0.1]/".to_owned(),
            "file:///etc/passwd".to_owned(),
        ] {
            let error = forward_once(&upstream, &url).await.unwrap_err();
            assert!(error.is_denied(), "{url}: {error:?}");
        }
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// A response the client stops reading is not read ahead: dropping the
    /// body aborts the upstream request.
    #[tokio::test(flavor = "multi_thread")]
    async fn dropping_a_forwarded_body_aborts_the_upstream() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (closed_tx, closed_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n")
                .await;
            let chunk = [b'x'; 16 * 1024];
            let mut written = 0usize;
            loop {
                let head = format!("{:x}\r\n", chunk.len());
                let wrote = socket.write_all(head.as_bytes()).await.is_ok()
                    && socket.write_all(&chunk).await.is_ok()
                    && socket.write_all(b"\r\n").await.is_ok();
                if !wrote {
                    break;
                }
                written += chunk.len();
                if written > 512 * 1024 * 1024 {
                    break;
                }
            }
            let _ = closed_tx.send(written);
        });
        let upstream = Upstream::new(Arc::new(client(port, scripted(vec![vec!["127.0.0.1"]]))));
        let response = upstream
            .send(UpstreamRequest {
                method: reqwest::Method::GET,
                url: format!("http://rebind.test:{port}/").parse().unwrap(),
                headers: HeaderMap::new(),
                body: UpstreamBody::Empty,
                decompress: false,
            })
            .await
            .unwrap();
        use futures_util::StreamExt;
        let mut body = response.body;
        let _ = body.next().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(body);
        let written = tokio::time::timeout(Duration::from_secs(10), closed_rx)
            .await
            .expect("the upstream connection was closed")
            .unwrap();
        // Socket buffers only: nowhere near the 512 MiB the server offers.
        assert!(written < 64 * 1024 * 1024, "{written} bytes written");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_rebinding_answer_is_refused_on_the_next_connection() {
        let (port, accepted) = closing_server().await;
        // First lookup: the allowed address. Second: an internal one.
        let client = client(
            port,
            scripted(vec![vec!["127.0.0.1"], vec!["169.254.169.254"]]),
        );
        let url = format!("http://rebind.test:{port}/");
        assert_eq!(fetch_once(&client, &url).await.unwrap(), 200);
        let error = fetch_once(&client, &url).await.unwrap_err();
        assert!(
            matches!(
                error,
                FetchError::Denied(Denied::Address {
                    class: "link-local",
                    ..
                })
            ),
            "{error:?}"
        );
        // The refused lookup never became a connection.
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_with_any_forbidden_address_is_refused_whole() {
        let (port, accepted) = closing_server().await;
        let client = client(port, scripted(vec![vec!["127.0.0.1", "10.0.0.5"]]));
        let error = fetch_once(&client, &format!("http://rebind.test:{port}/"))
            .await
            .unwrap_err();
        assert!(matches!(error, FetchError::Denied(_)), "{error:?}");
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn extra_ca_files_must_hold_usable_certificates() {
        let mut config = NetworkConfig::default();
        assert!(config.add_ca_pem(b"not a certificate").is_err());
        let bad = b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        assert!(config.add_ca_pem(bad).is_err());
        assert!(config.extra_roots.is_empty());
    }
}
