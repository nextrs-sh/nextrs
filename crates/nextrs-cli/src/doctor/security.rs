//! Security-relevant options, checked as `nextrs start` checks them:
//! `--v8-flags` (its own allowlist), the metrics address, the network
//! policy's exceptions (`--net-tls-insecure`, metadata ranges in
//! `--net-allow-addr`, `--net-ca-file`), `--allow-unsupported`, and
//! trusted proxies a loopback listener can never hear from. Each finding
//! names the option it concerns.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use nextrs_adapter::{BuildInfo, Severity};
use nextrs_runtime::NetworkConfig;
use nextrs_server::ForwardedHeaders;

use super::report::{Category, Finding, Level};
use super::{DOCS_CONFIG, DoctorArgs};
use crate::JsRuntime;

const DOCS_METRICS: &str =
    "https://github.com/nextrs-sh/nextrs/blob/main/docs/security.md#metrics-endpoint";
const DOCS_UNSUPPORTED: &str =
    "https://github.com/nextrs-sh/nextrs/blob/main/docs/security.md#unsupported-feature-bypass";
const DOCS_NETWORK: &str =
    "https://github.com/nextrs-sh/nextrs/blob/main/docs/configuration.md#outbound-network";
const DOCS_PROXIES: &str =
    "https://github.com/nextrs-sh/nextrs/blob/main/docs/configuration.md#reverse-proxies";

pub fn findings(
    args: &DoctorArgs,
    info: Option<&BuildInfo>,
    network: &Result<Option<NetworkConfig>, String>,
) -> Vec<Finding> {
    let mut out = Vec::new();
    out.extend(v8_flags(args));
    out.extend(metrics(args));
    if let Ok(Some(config)) = network {
        out.extend(network_exceptions(config));
    }
    out.extend(allow_unsupported(args, info));
    out.extend(unreachable_proxies(args));
    out
}

/// Heap and garbage-collector sizing flags, which V8 applies after the
/// limits NextRS sets (as `nextrs start` recognizes them).
fn sizes_heap(flag: &str) -> bool {
    let flag = flag.trim_start_matches('-').replace('_', "-");
    ["max-old-space-size", "max-semi-space-size", "max-heap-size"]
        .iter()
        .any(|k| flag.starts_with(k))
}

fn v8_flags(args: &DoctorArgs) -> Option<Finding> {
    let r = Category::RuntimeConfig;
    let given = args.limits.v8_flags.as_deref()?;
    let flags: Vec<String> = given.split_whitespace().map(str::to_owned).collect();
    if args.runtime.js_runtime == Some(JsRuntime::None) {
        return Some(
            Finding::new(
                "NEXTRS-DOC-418",
                Level::Info,
                r,
                "--v8-flags has no effect with --js-runtime none",
                "No isolate runs, so the flags are not used.",
            )
            .component("--v8-flags"),
        );
    }
    Some(
        match nextrs_runtime::check_v8_flags(&flags, args.limits.allow_unsafe_v8_flags) {
            Err(error) => Finding::new(
                "NEXTRS-DOC-418",
                Level::Error,
                r,
                "--v8-flags refused",
                format!("nextrs start refuses them: {error}"),
            )
            .component("--v8-flags")
            .docs(DOCS_CONFIG),
            Ok(unsafe_flags) if !unsafe_flags.is_empty() => Finding::new(
                "NEXTRS-DOC-418",
                Level::Warning,
                r,
                "V8 flags outside the tuning set (--allow-unsafe-v8-flags)",
                format!(
                    "{} change how V8 compiles or checks code, can write files, and some end \
                     the process. They are for diagnosis, not production; nextrs start logs \
                     them at error level.",
                    unsafe_flags.join(" ")
                ),
            )
            .component("--allow-unsafe-v8-flags")
            .suggest("Remove --allow-unsafe-v8-flags and those flags in production.")
            .docs(DOCS_CONFIG),
            Ok(_) if flags.iter().any(|f| sizes_heap(f)) => Finding::new(
                "NEXTRS-DOC-418",
                Level::Warning,
                r,
                "--v8-flags sets the heap size",
                "V8 applies these flags after the heap limit NextRS sets (from a container's \
                 limit, --js-heap-limit or a profile), so they replace it, and the memory \
                 checks above no longer describe the heaps. Doctor does not check that V8 \
                 knows each flag; nextrs start refuses unknown ones.",
            )
            .component("--v8-flags")
            .suggest("Use --js-heap-limit to size the heaps instead.")
            .docs(DOCS_CONFIG),
            Ok(_) => Finding::new(
                "NEXTRS-DOC-418",
                Level::Info,
                r,
                "Experimental V8 tuning flags",
                "The flags are in the heap and garbage-collector tuning set. They are for \
                 experiments, not validated defaults. Doctor does not check that V8 knows each \
                 flag; nextrs start refuses unknown ones.",
            )
            .component("--v8-flags")
            .docs(DOCS_CONFIG),
        },
    )
}

/// RFC 1918, unique-local and link-local addresses: reachable only inside
/// a private network (when routing is configured that way).
fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

fn metrics(args: &DoctorArgs) -> Option<Finding> {
    let r = Category::RuntimeConfig;
    let addr = args.limits.metrics_addr?;
    let ip = addr.ip();
    let exposed = "/metrics and /metrics.json have no authentication; they expose per-isolate \
                   state, process memory and the first line of the last isolate failure \
                   (application error text).";
    Some(if ip.is_loopback() {
        Finding::new(
            "NEXTRS-DOC-419",
            Level::Pass,
            r,
            "Metrics on a loopback address",
            format!("--metrics-addr {addr}: reachable from this host only."),
        )
        .component("--metrics-addr")
    } else if is_private(ip) {
        Finding::new(
            "NEXTRS-DOC-419",
            Level::Info,
            r,
            "Metrics on a private address",
            format!(
                "--metrics-addr {addr}: {exposed} Keep the address reachable only by the \
                 collector and the orchestrator."
            ),
        )
        .component("--metrics-addr")
        .docs(DOCS_METRICS)
    } else {
        Finding::new(
            "NEXTRS-DOC-419",
            Level::Warning,
            r,
            if ip.is_unspecified() {
                "Metrics on every interface"
            } else {
                "Metrics on a public address"
            },
            format!(
                "--metrics-addr {addr}: {exposed} Anyone who can reach the port can read them{}.",
                if ip.is_unspecified() {
                    "; in a container, that is whatever reaches the container's network, so \
                     never publish this port"
                } else {
                    ""
                }
            ),
        )
        .component("--metrics-addr")
        .suggest(
            "Bind the metrics listener to loopback or a private address that only the \
             collector reaches; otherwise block the port in a firewall or network policy.",
        )
        .docs(DOCS_METRICS)
    })
}

fn network_exceptions(config: &NetworkConfig) -> Vec<Finding> {
    let r = Category::RuntimeConfig;
    let mut out = Vec::new();
    for destination in &config.tls_insecure {
        out.push(
            Finding::new(
                "NEXTRS-DOC-420",
                Level::Warning,
                r,
                format!("TLS verification can be turned off for {destination}"),
                "--net-tls-insecure lets application code pass rejectUnauthorized: false for \
                 this destination: a connection there may then accept any certificate. nextrs \
                 start logs each such connection and counts it in the metrics.",
            )
            .component(format!("--net-tls-insecure {destination}"))
            .suggest("Trust the server's CA with --net-ca-file instead.")
            .docs(DOCS_NETWORK),
        );
    }
    for (range, address, service) in config.policy.allowed_metadata_addresses() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-420",
                Level::Warning,
                r,
                format!("--net-allow-addr {range} covers a cloud metadata address"),
                format!(
                    "{address} ({service}) is inside the range: on a host that serves it, \
                     application code can read the instance's credentials through any \
                     --net-allow destination that resolves to it."
                ),
            )
            .component(format!("--net-allow-addr {range}"))
            .suggest("Narrow the range so that it excludes the metadata address.")
            .docs(DOCS_NETWORK),
        );
    }
    if !config.extra_roots.is_empty() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-420",
                Level::Info,
                r,
                format!(
                    "{} extra certificate authorities trusted (--net-ca-file)",
                    config.extra_roots.len()
                ),
                "Trusted beside the built-in roots for fetch, sockets and remote images; \
                 certificates are still verified.",
            )
            .component("--net-ca-file")
            .docs(DOCS_NETWORK),
        );
    }
    out
}

fn allow_unsupported(args: &DoctorArgs, info: Option<&BuildInfo>) -> Option<Finding> {
    if !args.runtime.allow_unsupported {
        return None;
    }
    let r = Category::RuntimeConfig;
    let executor = args.runtime.js_runtime != Some(JsRuntime::None);
    let Some(info) = info else {
        return Some(
            Finding::new(
                "NEXTRS-DOC-421",
                Level::Warning,
                r,
                "--allow-unsupported removes a safety check",
                "Without a build, Doctor cannot tell which features nextrs start would skip.",
            )
            .component("--allow-unsupported")
            .docs(DOCS_UNSUPPORTED),
        );
    };
    // The features nextrs start would serve the build without (as its
    // startup check selects them).
    let skipped: Vec<&str> = info
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Unsupported)
        .filter(|d| !(executor && nextrs_adapter::EXECUTOR_FEATURES.contains(&d.code)))
        .map(|d| d.code)
        .collect();
    Some(if skipped.is_empty() {
        Finding::new(
            "NEXTRS-DOC-421",
            Level::Info,
            r,
            "--allow-unsupported is not needed for this build",
            "The build uses no feature nextrs start refuses; the flag only removes a safety \
             check for a later build.",
        )
        .component("--allow-unsupported")
        .suggest("Remove --allow-unsupported.")
        .docs(DOCS_UNSUPPORTED)
    } else {
        Finding::new(
            "NEXTRS-DOC-421",
            Level::Warning,
            r,
            "--allow-unsupported serves the build without features it uses",
            format!(
                "nextrs start skips them; it does not implement them: {}. Each is logged at \
                 error level at start.",
                skipped.join(", ")
            ),
        )
        .component("--allow-unsupported")
        .docs(DOCS_UNSUPPORTED)
    })
}

/// `--trusted-proxy` ranges that cannot contain any peer: a listener on a
/// loopback address (nextrs start's default `--host`) is reached from
/// loopback only, so a range without a loopback address never matches,
/// and the proxy's forwarded headers are removed.
fn unreachable_proxies(args: &DoctorArgs) -> Option<Finding> {
    let Ok(ForwardedHeaders::TrustedProxies(ranges)) = args.proxy.policy() else {
        return None;
    };
    let host = args.runtime.host.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    if !host.is_loopback() {
        return None;
    }
    let loopback = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];
    if ranges
        .iter()
        .any(|range| loopback.iter().any(|ip| range.contains(*ip)))
    {
        return None;
    }
    Some(
        Finding::new(
            "NEXTRS-DOC-422",
            Level::Warning,
            Category::RuntimeConfig,
            "--trusted-proxy ranges cannot match a loopback listener",
            format!(
                "nextrs start listens on {host}{}, so every connection comes from this host, \
                 and none of the trusted ranges contains a loopback address: the proxy's \
                 forwarded headers would be removed.",
                if args.runtime.host.is_none() {
                    " (the default --host)"
                } else {
                    ""
                }
            ),
        )
        .component("--trusted-proxy")
        .suggest(
            "With the proxy on this host, trust 127.0.0.1 (or ::1); with the proxy elsewhere, \
             bind --host to an address it can reach.",
        )
        .docs(DOCS_PROXIES),
    )
}

#[cfg(test)]
mod tests {
    use super::{is_private, sizes_heap};

    #[test]
    fn heap_sizing_flags_are_recognized_in_every_spelling() {
        assert!(sizes_heap("--max-old-space-size=256"));
        assert!(sizes_heap("--max_semi_space_size=8"));
        assert!(sizes_heap("max-heap-size=512"));
        assert!(!sizes_heap("--trace-gc"));
    }

    #[test]
    fn private_addresses_are_told_apart_from_public_ones() {
        for ip in [
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.0.1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "0.0.0.0", "2001:db8::1", "::"] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
    }
}
