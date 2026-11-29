//! Port of `generateETag` from `next/dist/server/lib/etag.js`.
//!
//! Next.js hashes the JavaScript string, so the input is UTF-16 code units
//! and the length suffix is the UTF-16 length, not the byte length.

pub(crate) fn generate_etag(payload: &str) -> String {
    // Over the code units as they are produced: collecting them first cost
    // a temporary of twice the payload's size per prerendered page (RE-5B).
    let mut state = Fnv1a52::default();
    for unit in payload.encode_utf16() {
        state.unit(unit);
    }
    state.etag()
}

/// The FNV-1a 52-bit hash `generateETag` uses, one UTF-16 code unit at a
/// time, with the count of units hashed.
#[derive(Clone, Copy)]
struct Fnv1a52 {
    v: [u64; 4],
    length: u64,
}

impl Default for Fnv1a52 {
    fn default() -> Self {
        Self {
            v: [0x2325, 0x8422, 0x9ce4, 0xcbf2],
            length: 0,
        }
    }
}

impl Fnv1a52 {
    fn unit(&mut self, unit: u16) {
        let [mut v0, v1, v2, v3] = self.v;
        v0 ^= u64::from(unit);
        let t0 = v0 * 435;
        let mut t1 = v1 * 435;
        let mut t2 = v2 * 435;
        let mut t3 = v3 * 435;
        t2 += v0 << 8;
        t3 += v1 << 8;
        t1 += t0 >> 16;
        let v0 = t0 & 0xffff;
        t2 += t1 >> 16;
        let v1 = t1 & 0xffff;
        let v3 = (t3 + (t2 >> 16)) & 0xffff;
        let v2 = t2 & 0xffff;
        self.v = [v0, v1, v2, v3];
        self.length += 1;
    }

    fn str(&mut self, text: &str) {
        for unit in text.encode_utf16() {
            self.unit(unit);
        }
    }

    fn etag(&self) -> String {
        let [v0, v1, v2, v3] = self.v;
        let hash =
            (v3 & 15) * 281_474_976_710_656 + v2 * 4_294_967_296 + v1 * 65_536 + (v0 ^ (v3 >> 4));
        format!("\"{}{}\"", to_base36(hash), to_base36(self.length))
    }
}

/// `generate_etag(&String::from_utf8_lossy(body))` over a body that arrives
/// in pieces (RE-5.1A: a prerendered body streamed from its file is never
/// held whole). Bytes are decoded as `from_utf8_lossy` decodes them, each
/// invalid sequence becoming one U+FFFD; a sequence split between two
/// pieces is completed by the next one.
#[derive(Clone, Copy, Default)]
pub(crate) struct EtagHasher {
    state: Fnv1a52,
    /// The start of a UTF-8 sequence the last piece ended inside.
    carry: [u8; 3],
    carried: usize,
}

impl EtagHasher {
    pub(crate) fn update(&mut self, mut bytes: &[u8]) {
        // A sequence the previous piece ended inside: it is resolved within
        // its first 4 bytes (the longest UTF-8 sequence).
        while self.carried > 0 && !bytes.is_empty() {
            let take = bytes.len().min(4 - self.carried);
            let mut joined = [0u8; 4];
            joined[..self.carried].copy_from_slice(&self.carry[..self.carried]);
            joined[self.carried..self.carried + take].copy_from_slice(&bytes[..take]);
            let joined = &joined[..self.carried + take];
            match first_item(joined) {
                Some((item, len)) => {
                    match item {
                        Some(c) => {
                            let mut units = [0u16; 2];
                            for unit in c.encode_utf16(&mut units) {
                                self.state.unit(*unit);
                            }
                        }
                        None => self.state.unit(0xFFFD),
                    }
                    let carried = self.carried;
                    self.carried = 0;
                    if len >= carried {
                        bytes = &bytes[len - carried..];
                    } else {
                        // Not reached (a carried prefix is valid as far as
                        // it goes), but decode the carried rest if it is.
                        let mut rest = [0u8; 3];
                        let n = carried - len;
                        rest[..n].copy_from_slice(&self.carry[len..carried]);
                        self.update(&rest[..n]);
                    }
                }
                // Still incomplete: every byte of `bytes` was taken.
                None => {
                    self.carry[self.carried..self.carried + take].copy_from_slice(&bytes[..take]);
                    self.carried += take;
                    return;
                }
            }
        }
        while !bytes.is_empty() {
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    self.state.str(text);
                    return;
                }
                Err(error) => {
                    let (valid, rest) = bytes.split_at(error.valid_up_to());
                    if let Ok(text) = std::str::from_utf8(valid) {
                        self.state.str(text);
                    }
                    match error.error_len() {
                        Some(invalid) => {
                            self.state.unit(0xFFFD);
                            bytes = &rest[invalid..];
                        }
                        // The piece ends inside a sequence (at most 3 bytes).
                        None => {
                            self.carry[..rest.len()].copy_from_slice(rest);
                            self.carried = rest.len();
                            return;
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn finish(mut self) -> String {
        // An incomplete sequence at the end is one U+FFFD.
        if self.carried > 0 {
            self.state.unit(0xFFFD);
        }
        self.state.etag()
    }
}

/// The first item of `bytes` as `from_utf8_lossy` decodes it: a character
/// (`Some`) or an invalid sequence (`None`, one U+FFFD), with its length in
/// bytes; `None` when `bytes` ends inside a sequence.
fn first_item(bytes: &[u8]) -> Option<(Option<char>, usize)> {
    let head = &bytes[..bytes.len().min(4)];
    let valid = match std::str::from_utf8(head) {
        Ok(text) => text,
        Err(error) if error.valid_up_to() > 0 => {
            std::str::from_utf8(&head[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(error) => return error.error_len().map(|n| (None, n)),
    };
    let c = valid.chars().next()?;
    Some((Some(c), c.len_utf8()))
}

fn to_base36(mut value: u64) -> String {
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

/// The `fresh` package next start judges every conditional request with
/// (`sendRenderResult` for pages, `send` for files): not fresh without a
/// validator or when the request says `Cache-Control: no-cache` (as
/// browsers and Node's fetch do for a forced revalidation); `If-None-Match`
/// matches strongly or weakly in either direction, and `*` alone always;
/// `If-Modified-Since` needs a Last-Modified no later than it. The status
/// does not matter (a 404 page with a matching ETag is a 304 too).
pub(crate) fn fresh(
    request: &axum::http::HeaderMap,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> bool {
    use axum::http::header;
    let joined = |name: header::HeaderName| joined(request, &name);
    let since = joined(header::IF_MODIFIED_SINCE);
    let none_match = joined(header::IF_NONE_MATCH);
    if since.is_none() && none_match.is_none() {
        return false;
    }
    if joined(header::CACHE_CONTROL).is_some_and(|cc| has_no_cache(&cc)) {
        return false;
    }
    if let Some(none_match) = none_match.as_deref()
        && none_match != "*"
    {
        let Some(etag) = etag else {
            return false;
        };
        let weak = format!("W/{etag}");
        let matched = none_match
            .split(',')
            .map(|token| token.trim_matches(' '))
            .any(|token| token == etag || token == weak || format!("W/{token}") == etag);
        if !matched {
            return false;
        }
    }
    if let Some(since) = since {
        let date = |text: &str| httpdate::parse_http_date(text).ok();
        let not_modified = match (last_modified.and_then(date), date(&since)) {
            (Some(modified), Some(since)) => modified <= since,
            _ => false,
        };
        if !not_modified {
            return false;
        }
    }
    true
}

/// A request header's values joined with ", " as Node joins repeated
/// headers; `None` when absent or empty (falsy in JavaScript).
fn joined(request: &axum::http::HeaderMap, name: &axum::http::HeaderName) -> Option<String> {
    let values: Vec<&str> = request
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    Some(values.join(", ")).filter(|v| !v.is_empty())
}

/// RFC 9110 section 8.8.3.2, the strong comparison: both entity tags
/// strong (no `W/`) and identical.
pub(crate) fn strong_eq(a: &str, b: &str) -> bool {
    !a.starts_with("W/") && !b.starts_with("W/") && a == b
}

/// Whether a file request's preconditions fail (RFC 9110 sections 13.1.1,
/// 13.1.4 and 13.2.2 steps 1 and 2), so the answer is 412.
///
/// - `If-Match` takes precedence: `*` holds for any existing file;
///   otherwise one listed entity tag must equal the file's with the strong
///   comparison. Static files carry a weak ETag (`W/"<size>-<mtime>"`, as
///   with next start), so a listed tag never matches them and only `*`
///   passes.
/// - Without `If-Match`, `If-Unmodified-Since` holds when the file was
///   modified no later than the date (compared in whole seconds, the
///   resolution of `Last-Modified`). A value that is not an HTTP-date is
///   ignored; a file without a modification time fails it.
///
/// next start (`send`) compares `If-Match` weakly, accepts any date
/// `Date.parse` reads, and turns the resulting 412 into a 500 error page;
/// NextRS answers 412 (engineering/compatibility.md, intended differences).
pub(crate) fn precondition_failed(
    request: &axum::http::HeaderMap,
    etag: Option<&str>,
    modified: Option<std::time::SystemTime>,
) -> bool {
    use axum::http::header;
    if let Some(if_match) = joined(request, &header::IF_MATCH) {
        let tokens: Vec<&str> = if_match
            .split(',')
            .map(|t| t.trim_matches(|c| c == ' ' || c == '\t'))
            .filter(|t| !t.is_empty())
            .collect();
        if !tokens.is_empty() {
            let matched = tokens
                .iter()
                .any(|token| *token == "*" || etag.is_some_and(|etag| strong_eq(token, etag)));
            return !matched;
        }
    }
    let Some(since) = joined(request, &header::IF_UNMODIFIED_SINCE) else {
        return false;
    };
    let Ok(since) = httpdate::parse_http_date(since.trim()) else {
        return false;
    };
    let seconds = |t: std::time::SystemTime| {
        t.duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    };
    match modified {
        Some(modified) => seconds(modified) > seconds(since),
        None => true,
    }
}

/// `/(?:^|,)\s*?no-cache\s*?(?:,|$)/` from `fresh`.
fn has_no_cache(cache_control: &str) -> bool {
    cache_control
        .split(',')
        .any(|directive| directive.trim_matches(|c: char| c.is_whitespace()) == "no-cache")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values computed with Next.js 16.4.3:
    //   node -e 'console.log(require("next/dist/server/lib/etag").generateETag(s))'
    fn request(pairs: &[(&str, &str)]) -> axum::http::HeaderMap {
        let mut map = axum::http::HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    /// Cases checked against next start 16.4.3 (and the fresh package).
    #[test]
    fn freshness_follows_the_fresh_package() {
        let etag = Some("\"abc\"");
        assert!(!super::fresh(&request(&[]), etag, None));
        assert!(super::fresh(
            &request(&[("if-none-match", "\"abc\"")]),
            etag,
            None
        ));
        assert!(super::fresh(
            &request(&[("if-none-match", "W/\"abc\"")]),
            etag,
            None
        ));
        assert!(super::fresh(
            &request(&[("if-none-match", "\"x\", \"abc\"")]),
            etag,
            None
        ));
        assert!(!super::fresh(
            &request(&[("if-none-match", "\"x\"")]),
            etag,
            None
        ));
        // A forced revalidation is never answered from the validator.
        assert!(!super::fresh(
            &request(&[("if-none-match", "\"abc\""), ("cache-control", "no-cache")]),
            etag,
            None
        ));
        assert!(!super::fresh(
            &request(&[
                ("if-none-match", "\"abc\""),
                ("cache-control", "max-age=0, no-cache")
            ]),
            etag,
            None
        ));
        assert!(super::fresh(
            &request(&[
                ("if-none-match", "\"abc\""),
                ("cache-control", "no-cache-x")
            ]),
            etag,
            None
        ));
        // `*` alone matches anything; inside a list it is a token like any other.
        assert!(super::fresh(
            &request(&[("if-none-match", "*")]),
            etag,
            None
        ));
        assert!(super::fresh(
            &request(&[("if-none-match", "*")]),
            None,
            None
        ));
        assert!(!super::fresh(
            &request(&[("if-none-match", "\"a\", *")]),
            etag,
            None
        ));
        // A weak validator stored matches its strong spelling in the request.
        assert!(super::fresh(
            &request(&[("if-none-match", "\"abc\"")]),
            Some("W/\"abc\""),
            None
        ));
        let modified = Some("Sun, 08 Nov 2026 10:00:00 GMT");
        assert!(super::fresh(
            &request(&[("if-modified-since", "Sun, 08 Nov 2026 10:00:00 GMT")]),
            None,
            modified
        ));
        assert!(!super::fresh(
            &request(&[("if-modified-since", "Sun, 08 Nov 2026 09:59:59 GMT")]),
            None,
            modified
        ));
        assert!(!super::fresh(
            &request(&[("if-modified-since", "Sun, 08 Nov 2026 10:00:00 GMT")]),
            None,
            None
        ));
    }

    #[test]
    fn matches_next_js_for_ascii() {
        assert_eq!(generate_etag(""), "\"78p3gz236i0\"");
        assert_eq!(generate_etag("hello world"), "\"stglysbf6mb\"");
    }

    /// The streaming hasher equals the whole-body function on every split
    /// of bodies mixing ASCII, 2-, 3- and 4-byte characters, and invalid,
    /// truncated and overlong sequences.
    #[test]
    fn the_streaming_hasher_equals_the_whole_body_etag() {
        let pieces: &[&[u8]] = &[
            b"<html>",
            "é".as_bytes(),
            "€".as_bytes(),
            "𝄞".as_bytes(),
            b"\xff",
            b"\xe2\x82",
            b"\xf0\x9d\x84",
            b"\xc0\xaf",
            b"\xed\xa0\x80",
            b"\x80\x80",
            b"\xf4\x90\x80\x80",
            b"a",
            b"\xe0\x80",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let whole = |body: &[u8]| generate_etag(&String::from_utf8_lossy(body));
        for _ in 0..2000 {
            let mut body = Vec::new();
            for _ in 0..(next() % 24) {
                body.extend_from_slice(pieces[(next() % pieces.len() as u64) as usize]);
            }
            let expected = whole(&body);
            // Every single split, and random multi-way splits.
            for split in 0..=body.len() {
                let mut hasher = EtagHasher::default();
                hasher.update(&body[..split]);
                hasher.update(&body[split..]);
                assert_eq!(hasher.finish(), expected, "{body:?} split at {split}");
            }
            let mut hasher = EtagHasher::default();
            let mut rest = &body[..];
            while !rest.is_empty() {
                let n = ((next() % 4) as usize).min(rest.len());
                hasher.update(&rest[..n]);
                rest = &rest[n..];
            }
            assert_eq!(hasher.finish(), expected, "{body:?} random pieces");
        }
        assert_eq!(EtagHasher::default().finish(), whole(b""));
    }

    #[test]
    fn hashes_utf16_code_units() {
        // "…" is one UTF-16 unit but three UTF-8 bytes; "😀" is two units.
        assert_eq!(generate_etag("Loading…"), "\"yy15vje2q08\"");
        assert_eq!(generate_etag("😀"), "\"c26v2dkjuu2\"");
    }

    #[test]
    fn if_match_uses_the_strong_comparison() {
        let weak = Some("W/\"13e69-1a201c1de77\"");
        let strong = Some("\"abc\"");
        let failed =
            |pairs: &[(&str, &str)], etag| precondition_failed(&request(pairs), etag, None);
        // Strong tags: equal passes, different fails, lists pass on any.
        assert!(!failed(&[("if-match", "\"abc\"")], strong));
        assert!(failed(&[("if-match", "\"abd\"")], strong));
        assert!(!failed(&[("if-match", "\"x\", \"abc\"")], strong));
        assert!(!failed(
            &[("if-match", "\"x\""), ("if-match", "\"abc\"")],
            strong
        ));
        // Weak tags never match, in either position, even when identical.
        assert!(failed(&[("if-match", "W/\"abc\"")], strong));
        assert!(failed(&[("if-match", "W/\"13e69-1a201c1de77\"")], weak));
        assert!(failed(&[("if-match", "\"13e69-1a201c1de77\"")], weak));
        // `*` holds for an existing representation, with or without a tag.
        assert!(!failed(&[("if-match", "*")], weak));
        assert!(!failed(&[("if-match", "*")], None));
        // No validator: only `*` can hold.
        assert!(failed(&[("if-match", "\"abc\"")], None));
        // An empty value is no precondition.
        assert!(!failed(&[("if-match", " ")], strong));
        assert!(!failed(&[], strong));
    }

    #[test]
    fn if_unmodified_since_compares_whole_seconds() {
        let modified = httpdate::parse_http_date("Sun, 08 Nov 2026 10:00:00 GMT").unwrap()
            + std::time::Duration::from_millis(700);
        let failed = |since: &str, modified| {
            precondition_failed(&request(&[("if-unmodified-since", since)]), None, modified)
        };
        assert!(!failed("Sun, 08 Nov 2026 10:00:00 GMT", Some(modified)));
        assert!(!failed("Mon, 09 Nov 2026 10:00:00 GMT", Some(modified)));
        assert!(failed("Sun, 08 Nov 2026 09:59:59 GMT", Some(modified)));
        // The obsolete HTTP-date formats are dates too (RFC 9110 5.6.7).
        assert!(failed("Sunday, 08-Nov-26 09:59:59 GMT", Some(modified)));
        assert!(failed("Sun Nov  8 09:59:59 2026", Some(modified)));
        // Not an HTTP-date: ignored (next start's Date.parse reads ISO dates).
        assert!(!failed("2000-01-01", Some(modified)));
        assert!(!failed("garbage", Some(modified)));
        // No modification time: the condition cannot hold.
        assert!(failed("Sun, 08 Nov 2026 10:00:00 GMT", None));
    }

    #[test]
    fn if_match_takes_precedence_over_if_unmodified_since() {
        let modified = Some(httpdate::parse_http_date("Sun, 08 Nov 2026 10:00:00 GMT").unwrap());
        let past = ("if-unmodified-since", "Sat, 01 Jan 2000 00:00:00 GMT");
        let future = ("if-unmodified-since", "Fri, 01 Jan 2100 00:00:00 GMT");
        let strong = Some("\"abc\"");
        // A passing If-Match ignores a failing date, a failing one a passing date.
        assert!(!precondition_failed(
            &request(&[("if-match", "\"abc\""), past]),
            strong,
            modified
        ));
        assert!(precondition_failed(
            &request(&[("if-match", "\"x\""), future]),
            strong,
            modified
        ));
        assert!(!precondition_failed(
            &request(&[("if-match", "*"), past]),
            strong,
            modified
        ));
    }
}
