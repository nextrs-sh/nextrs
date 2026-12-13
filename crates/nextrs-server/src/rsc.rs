//! RSC cache-busting check, ported from Next.js 16.4.3
//! `shared/lib/router/utils/cache-busting-search-param.js` and
//! `client/components/router-reducer/set-cache-busting-search-param.js`.
//!
//! An RSC request must carry `_rsc=<hash of the router headers>`; otherwise
//! Next.js answers 307 to the URL with the expected value. This keeps CDNs
//! that ignore `Vary` from serving a payload for the wrong router state.

use std::borrow::Cow;

use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

pub(crate) const RSC_QUERY: &str = "_rsc";
pub(crate) const STATE_TREE_HEADER: &str = "next-router-state-tree";
pub(crate) const NEXT_URL_HEADER: &str = "next-url";

pub(crate) struct RouterHeaders<'a> {
    pub prefetch: Option<Cow<'a, str>>,
    pub segment_prefetch: Option<Cow<'a, str>>,
    pub state_tree: Option<Cow<'a, str>>,
    pub next_url: Option<Cow<'a, str>>,
}

/// A request header as Node's `req.headers` holds it, which is what Next's
/// render reads: repeated values joined with `", "`, bytes as Latin-1. The
/// `_rsc` check reads router headers the same way. One visible-ASCII value
/// is borrowed.
fn node_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<Cow<'a, str>> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_none()
        && let Ok(text) = first.to_str()
    {
        return Some(Cow::Borrowed(text));
    }
    let mut joined = String::new();
    for (i, value) in headers.get_all(name).iter().enumerate() {
        if i > 0 {
            joined.push_str(", ");
        }
        joined.extend(value.as_bytes().iter().map(|&byte| char::from(byte)));
    }
    Some(Cow::Owned(joined))
}

impl<'a> RouterHeaders<'a> {
    pub fn from_headers(headers: &'a HeaderMap, prefetch: &str, segment: &str) -> Self {
        let raw_prefetch = node_header(headers, prefetch);
        // base-server reads `header || meta`: an empty segment header falls
        // back to the request meta, which holds that (empty) header only for
        // a prefetch (`next-router-prefetch: 1`); otherwise it is absent.
        let prefetch_one = raw_prefetch.as_deref() == Some("1");
        Self {
            segment_prefetch: node_header(headers, segment)
                .filter(|v| !v.is_empty() || prefetch_one),
            // base-server only forwards the prefetch kinds it understands.
            prefetch: raw_prefetch.filter(|v| matches!(&**v, "1" | "2" | "3")),
            state_tree: node_header(headers, STATE_TREE_HEADER),
            next_url: node_header(headers, NEXT_URL_HEADER),
        }
    }

    fn input(&self) -> Option<String> {
        if self.prefetch.as_deref().is_none_or(|p| p == "0")
            && self.segment_prefetch.is_none()
            && self.state_tree.is_none()
            && self.next_url.is_none()
        {
            return None;
        }
        Some(
            [
                self.prefetch.as_deref().unwrap_or("0"),
                self.segment_prefetch.as_deref().unwrap_or("0"),
                self.state_tree.as_deref().unwrap_or("0"),
                self.next_url.as_deref().unwrap_or("0"),
            ]
            .join(","),
        )
    }

    /// SHA-256 truncated to 96 bits, base64url without padding.
    pub fn expected_hash(&self) -> String {
        self.input().map_or_else(String::new, |input| {
            URL_SAFE_NO_PAD.encode(&Sha256::digest(input.as_bytes())[..12])
        })
    }

    /// 5-character djb2 form still accepted for clients without WebCrypto.
    fn legacy_hash(&self) -> String {
        self.input().map_or_else(String::new, |input| {
            let mut hash: u32 = 5381;
            for unit in input.encode_utf16() {
                hash = (hash << 5).wrapping_add(hash).wrapping_add(u32::from(unit));
            }
            let mut digits = to_base36(hash);
            digits.truncate(5);
            digits
        })
    }

    pub fn matches(&self, actual: Option<&str>) -> bool {
        match actual {
            None => false,
            Some(actual) => actual == self.expected_hash() || actual == self.legacy_hash(),
        }
    }
}

/// base-server's `isRSCRequestHeader`: an RSC request carries the RSC
/// header with exactly the value `1`. Node joins a repeated header
/// (`1, 1`), which is not one.
pub(crate) fn is_rsc_request(headers: &HeaderMap, name: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    matches!((values.next(), values.next()), (Some(value), None) if value == "1")
}

/// First `_rsc` value in a raw query string (decoded like `URLSearchParams`).
pub(crate) fn query_hash(query: Option<&str>) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == RSC_QUERY).then(|| {
            percent_encoding::percent_decode_str(&value.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned()
        })
    })
}

/// Rebuilds the query with `_rsc=<hash>` the way Next.js does, preserving the
/// other pairs verbatim.
pub(crate) fn redirect_target(path: &str, query: Option<&str>, hash: &str) -> String {
    let mut pairs: Vec<&str> = query
        .unwrap_or("")
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("_rsc="))
        .collect();
    let own = if hash.is_empty() {
        RSC_QUERY.to_owned()
    } else {
        format!("{RSC_QUERY}={hash}")
    };
    pairs.push(&own);
    format!("{path}?{}", pairs.join("&"))
}

fn to_base36(mut value: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    out.reverse();
    String::from_utf8(out).expect("base36 digits are ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsc_requests_carry_exactly_one() {
        let map = |values: &[&'static str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append("rsc", axum::http::HeaderValue::from_static(value));
            }
            headers
        };
        assert!(is_rsc_request(&map(&["1"]), "rsc"));
        for values in [&[][..], &["0"], &["true"], &["1", "1"], &["1", ""], &[" 1"]] {
            assert!(!is_rsc_request(&map(values), "rsc"), "{values:?}");
        }
    }

    fn headers<'a>(
        prefetch: Option<&'a str>,
        segment: Option<&'a str>,
        tree: Option<&'a str>,
        url: Option<&'a str>,
    ) -> RouterHeaders<'a> {
        RouterHeaders {
            prefetch: prefetch.map(Cow::Borrowed),
            segment_prefetch: segment.map(Cow::Borrowed),
            state_tree: tree.map(Cow::Borrowed),
            next_url: url.map(Cow::Borrowed),
        }
    }

    // The hash input is what Node's req.headers holds (Next's
    // render reads that): repeated values joined, bytes as Latin-1. Hashes
    // from Next.js 16.4.6 computeCacheBustingSearchParam for the joined
    // strings ("a, b", "\u{e9}t\u{e9}", "/_tree, /x").
    #[test]
    fn router_headers_are_read_as_node_joins_them() {
        use axum::http::HeaderValue;
        let mut map = HeaderMap::new();
        map.append(STATE_TREE_HEADER, HeaderValue::from_static("a"));
        map.append(STATE_TREE_HEADER, HeaderValue::from_static("b"));
        let router = RouterHeaders::from_headers(&map, "next-router-prefetch", "seg");
        assert_eq!(router.state_tree.as_deref(), Some("a, b"));
        assert_eq!(router.expected_hash(), "BJeZyfM4SwrAISCk");
        assert_eq!(router.legacy_hash(), "tdcir");

        let mut map = HeaderMap::new();
        map.insert(
            STATE_TREE_HEADER,
            HeaderValue::from_bytes(b"\xe9t\xe9").unwrap(),
        );
        let router = RouterHeaders::from_headers(&map, "next-router-prefetch", "seg");
        assert_eq!(router.state_tree.as_deref(), Some("\u{e9}t\u{e9}"));
        assert_eq!(router.expected_hash(), "uDy-LCDTrTOqSkSP");
        assert_eq!(router.legacy_hash(), "ktn3r");
        assert!(!router.matches(Some("")), "not an absent header");

        let mut map = HeaderMap::new();
        map.insert("next-router-prefetch", HeaderValue::from_static("1"));
        map.append("seg", HeaderValue::from_static("/_tree"));
        map.append("seg", HeaderValue::from_static("/x"));
        let router = RouterHeaders::from_headers(&map, "next-router-prefetch", "seg");
        assert_eq!(router.expected_hash(), "r4669-Z61pCpkUxe");
        assert_eq!(router.legacy_hash(), "k8jer");

        // A repeated prefetch header ("1, 1") is no prefetch kind.
        let mut map = HeaderMap::new();
        map.append("next-router-prefetch", HeaderValue::from_static("1"));
        map.append("next-router-prefetch", HeaderValue::from_static("1"));
        let router = RouterHeaders::from_headers(&map, "next-router-prefetch", "seg");
        assert!(router.prefetch.is_none());
        // One plain value is borrowed, not copied.
        let mut map = HeaderMap::new();
        map.insert(STATE_TREE_HEADER, HeaderValue::from_static("tree"));
        let router = RouterHeaders::from_headers(&map, "next-router-prefetch", "seg");
        assert!(matches!(router.state_tree, Some(Cow::Borrowed("tree"))));
    }

    // Vectors from Next.js 16.4.3 computeCacheBustingSearchParam /
    // computeLegacyCacheBustingSearchParam.
    #[test]
    fn hashes_match_next_js() {
        let cases = [
            (headers(None, None, None, None), "", ""),
            (
                headers(Some("1"), Some("/_tree"), None, None),
                "_i_aeImnuN6u1u1r",
                "1r34m",
            ),
            (
                headers(Some("1"), None, None, None),
                "HEAvJdHAQJrUAe2K",
                "bl95g",
            ),
            (
                headers(None, None, Some("%5B%22%22%5D"), None),
                "WCzv4JOXuLb8w6j7",
                "1ch7l",
            ),
            (
                headers(Some("2"), Some("/__PAGE__"), Some("tree"), Some("/books")),
                "ZCV9ZZp7CUUxve5u",
                "l4ef9",
            ),
        ];
        for (input, expected, legacy) in cases {
            assert_eq!(input.expected_hash(), expected);
            assert_eq!(input.legacy_hash(), legacy);
            assert!(input.matches(Some(expected)));
        }
    }

    // Next.js 16.4.6 base-server: `segmentHeader || meta`, the meta set to
    // the header only for `next-router-prefetch: 1`. An empty header is
    // absent otherwise (the hash of no router headers is ""), and hashes as
    // "" with the prefetch.
    #[test]
    fn an_empty_segment_header_counts_only_with_a_prefetch() {
        use axum::http::HeaderValue;
        let map = |pairs: &[(&'static str, &'static str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.append(*name, HeaderValue::from_static(value));
            }
            map
        };
        let alone = map(&[("seg", "")]);
        let router = RouterHeaders::from_headers(&alone, "next-router-prefetch", "seg");
        assert!(router.segment_prefetch.is_none());
        assert_eq!(router.expected_hash(), "");
        let with_two = map(&[("seg", ""), ("next-router-prefetch", "2")]);
        let router = RouterHeaders::from_headers(&with_two, "next-router-prefetch", "seg");
        assert!(router.segment_prefetch.is_none());
        assert_eq!(
            router.expected_hash(),
            headers(Some("2"), None, None, None).expected_hash()
        );
        let with_one = map(&[("seg", ""), ("next-router-prefetch", "1")]);
        let router = RouterHeaders::from_headers(&with_one, "next-router-prefetch", "seg");
        assert_eq!(router.segment_prefetch.as_deref(), Some(""));
        assert_eq!(
            router.expected_hash(),
            headers(Some("1"), Some(""), None, None).expected_hash()
        );
        assert_ne!(
            router.expected_hash(),
            headers(Some("1"), None, None, None).expected_hash()
        );
    }

    #[test]
    fn missing_param_never_matches() {
        assert!(!headers(None, None, None, None).matches(None));
        assert!(headers(None, None, None, None).matches(Some("")));
    }

    #[test]
    fn redirect_preserves_other_pairs() {
        assert_eq!(redirect_target("/", None, ""), "/?_rsc");
        assert_eq!(
            redirect_target("/", Some("a=1&_rsc=old&q=a%20b"), "h"),
            "/?a=1&q=a%20b&_rsc=h"
        );
        assert_eq!(query_hash(Some("a=1&_rsc")), Some(String::new()));
        assert_eq!(query_hash(Some("a=1")), None);
    }
}
