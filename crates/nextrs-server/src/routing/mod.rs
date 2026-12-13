//! Next's routing rules at request time: the header, redirect and rewrite
//! rules of `routes-manifest.json` and the proxy's matchers, applied the
//! way `next start` applies them (`resolve-routes.js`, `filesystem.js`).
//!
//! Matching uses the regexes Next wrote into the manifests (through
//! `fancy-regex`: they use lookarounds); the rest (params, `has`, and
//! building destinations) is a port of Next's own functions, checked
//! against them by `tests/routing_vectors.rs`.

pub mod destination;
pub mod path_to_regexp;
pub mod query;
pub mod url;

use fancy_regex::{Regex, RegexBuilder};
use nextrs_adapter::{HasSpec, ProxyMatcher, RuleSpec};

pub use self::destination::is_interception_route_app_path;
use self::destination::{HasCondition, HasKind, RequestView, match_has};
use self::path_to_regexp::Key;
use self::query::{JsMap, decode_uri_component};

/// Which list a rule came from; decides case sensitivity and Next's
/// treatment of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    Header,
    Redirect,
    BeforeFiles,
    AfterFiles,
    Fallback,
}

#[derive(Debug)]
pub struct Rule {
    pub kind: RuleKind,
    pub source: String,
    regex: Regex,
    keys: Vec<Key>,
    has: Vec<HasCondition>,
    missing: Vec<HasCondition>,
    pub destination: Option<String>,
    pub status: Option<u16>,
    pub headers: Vec<(String, String)>,
    /// Added by Next itself (its trailing-slash redirects).
    pub internal: bool,
}

fn has_conditions(specs: &[HasSpec]) -> Result<Vec<HasCondition>, String> {
    specs
        .iter()
        .map(|spec| {
            let kind = match spec.kind.as_str() {
                "header" => HasKind::Header,
                "cookie" => HasKind::Cookie,
                "query" => HasKind::Query,
                "host" => HasKind::Host,
                other => return Err(format!("unknown has/missing type {other:?}")),
            };
            HasCondition::new(kind, spec.key.as_deref(), spec.value.as_deref())
        })
        .collect()
}

/// A routing regex that could not be evaluated for a request.
///
/// `fancy-regex` runs patterns with lookarounds on a backtracking engine and
/// stops after a fixed number of backtracking steps (1,000,000) with an
/// error, where JavaScript would keep going and eventually answer. Routing
/// then cannot tell whether a rule or proxy matcher applies, so it must not
/// guess "no match": skipping a proxy or a redirect could skip an access
/// check. The caller fails the request instead (fail closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchError {
    /// The rule's `source`, or the proxy matcher's or condition's regex.
    pub pattern: String,
    pub error: String,
}

impl std::fmt::Display for MatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot evaluate {:?}: {}", self.pattern, self.error)
    }
}

impl std::error::Error for MatchError {}

pub(crate) fn match_error(pattern: &str, error: fancy_regex::Error) -> MatchError {
    MatchError {
        pattern: pattern.to_owned(),
        error: error.to_string(),
    }
}

/// A JavaScript regex source compiled as `new RegExp(source, flags)`.
///
/// Next builds these without the `u` flag, so `\d`, `\w` and `\b` are
/// ASCII, and `\s` is JavaScript's whitespace set. Rust's are Unicode
/// (`\d` matches `٣`), so a matcher like `/user/:id(\d+)` would decide
/// differently from Next: [`js_classes`] spells them out first.
pub(crate) fn js_regex(source: &str, case_insensitive: bool) -> Result<Regex, String> {
    RegexBuilder::new(&js_classes(source))
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|error| format!("regex {source:?}: {error}"))
}

const JS_WORD: &str = "0-9A-Za-z_";
/// ECMAScript `WhiteSpace` and `LineTerminator` (`\s` with or without `u`).
/// Unlike Rust's `\s` it has U+FEFF and not U+0085.
const JS_SPACE: &str = "\\t\\n\\x0B\\x0C\\r \\x{A0}\\x{1680}\\x{2000}-\\x{200A}\\x{2028}\\x{2029}\\x{202F}\\x{205F}\\x{3000}\\x{FEFF}";

/// Rewrites a JavaScript (no `u` flag) regex source for Rust, escape by
/// escape, from an allowlist of what JavaScript gives a meaning to:
///
/// - `\d \D \w \W \s \S` as explicit ASCII sets (inside a bracket class
///   too, negations as nested classes), `\b \B` as ASCII lookarounds, and
///   `[\b]` as backspace;
/// - `\t \n \v \f \r`, backreferences `\1`-`\9`, and escaped
///   punctuation, unchanged (same meaning in both);
/// - `\0` (not before a digit), `\cX`, `\xHH` and `\uHHHH` in Rust's
///   spelling; `\k` before a group name where the pattern has named groups.
///
/// Any other escaped character is the character itself, as in JavaScript
/// (Annex B identity escapes): `\A`, `\z`, `\p{L}`, `\x{41}` (an `x`),
/// `\u{41}`, `\g`, `\é`... Rust's regex syntax would give many of these a
/// meaning of its own, or refuse them.
fn js_classes(source: &str) -> std::borrow::Cow<'_, str> {
    // Escapes, classes and `.` are the only parts read differently.
    if !source.contains(['\\', '[', '.']) {
        return std::borrow::Cow::Borrowed(source);
    }
    let named_groups = source.match_indices("(?<").any(|(at, _)| {
        source[at + 3..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$')
    });
    let mut out = String::with_capacity(source.len() + 16);
    let chars: Vec<char> = source.chars().collect();
    let hex = |from: usize, n: usize| -> Option<u32> {
        let digits: String = chars.get(from..from + n)?.iter().collect();
        if digits.len() == n && digits.chars().all(|c| c.is_ascii_hexdigit()) {
            u32::from_str_radix(&digits, 16).ok()
        } else {
            None
        }
    };
    let push_code = |out: &mut String, code: u32| out.push_str(&format!("\\x{{{code:X}}}"));
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '\\' => {
                let Some(&next) = chars.get(i) else {
                    out.push('\\');
                    break;
                };
                i += 1;
                let set = match next {
                    'd' | 'D' => Some("0-9"),
                    'w' | 'W' => Some(JS_WORD),
                    's' | 'S' => Some(JS_SPACE),
                    _ => None,
                };
                match (set, in_class) {
                    (Some(set), false) => {
                        out.push('[');
                        if next.is_ascii_uppercase() {
                            out.push('^');
                        }
                        out.push_str(set);
                        out.push(']');
                    }
                    (Some(set), true) if next.is_ascii_lowercase() => out.push_str(set),
                    (Some(set), true) => {
                        out.push_str("[^");
                        out.push_str(set);
                        out.push(']');
                    }
                    (None, true) if next == 'b' => out.push_str("\\x08"),
                    (None, false) if next == 'b' => out.push_str(
                        "(?:(?<=[0-9A-Za-z_])(?![0-9A-Za-z_])|(?<![0-9A-Za-z_])(?=[0-9A-Za-z_]))",
                    ),
                    (None, false) if next == 'B' => out.push_str(
                        "(?:(?<=[0-9A-Za-z_])(?=[0-9A-Za-z_])|(?<![0-9A-Za-z_])(?![0-9A-Za-z_]))",
                    ),
                    (None, _) => match next {
                        't' | 'n' | 'v' | 'f' | 'r' | '1'..='9' => {
                            out.push('\\');
                            out.push(next);
                        }
                        // NUL, or Annex B's legacy octal escape (`\012`): up
                        // to three octal digits from 0-3, two from 4-7.
                        '0' => {
                            let mut code = 0;
                            let mut taken = 0;
                            while taken < 2
                                && let Some(digit) = chars.get(i).and_then(|c| c.to_digit(8))
                                && code * 8 + digit <= 0o377
                            {
                                code = code * 8 + digit;
                                i += 1;
                                taken += 1;
                            }
                            push_code(&mut out, code);
                        }
                        'c' => match chars.get(i) {
                            Some(&letter) if letter.is_ascii_alphabetic() => {
                                i += 1;
                                push_code(&mut out, u32::from(letter) % 32);
                            }
                            // Annex B: inside a class `\c` also takes a digit or `_`.
                            Some(&other)
                                if in_class && (other.is_ascii_digit() || other == '_') =>
                            {
                                i += 1;
                                push_code(&mut out, u32::from(other) % 32);
                            }
                            // `\c` before anything else is a backslash and a `c`.
                            _ => out.push_str("\\\\c"),
                        },
                        'x' => match hex(i, 2) {
                            Some(code) => {
                                i += 2;
                                push_code(&mut out, code);
                            }
                            None => out.push('x'),
                        },
                        'u' => match hex(i, 4) {
                            Some(code) => {
                                i += 4;
                                push_code(&mut out, code);
                            }
                            None => out.push('u'),
                        },
                        'k' if named_groups => out.push_str("\\k"),
                        // fancy-regex reads `\<` and `\>` as word boundaries.
                        '<' | '>' => out.push(next),
                        c if c.is_ascii_punctuation() => {
                            out.push('\\');
                            out.push(c);
                        }
                        // Letters, digits and any other character: itself.
                        c => out.push(c),
                    },
                }
            }
            // JavaScript's empty classes: `[]` matches nothing, `[^]` any
            // character (Rust reads a leading `]` as a member).
            '[' if !in_class && chars.get(i) == Some(&']') => {
                i += 1;
                out.push_str("(?!)");
            }
            '[' if !in_class && chars.get(i) == Some(&'^') && chars.get(i + 1) == Some(&']') => {
                i += 2;
                out.push_str("(?s:.)");
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                // A leading `^` keeps its meaning; a `]` right after it is
                // handled above only for `[^]`.
                if chars.get(i) == Some(&'^') {
                    i += 1;
                    out.push('^');
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            // Inside a class Rust reads `[` as a nested class and `&&`, `~~`
            // as set operations; in JavaScript they are members. (A doubled
            // `-` is a range error in JavaScript and a set difference,
            // which only narrows, in Rust.)
            // Written as code points: unambiguous to both engines.
            '[' | '&' | '~' if in_class => push_code(&mut out, u32::from(c)),
            // JavaScript's `.` (no `s` flag) excludes all four line
            // terminators; Rust's only `\n`.
            '.' if !in_class => out.push_str("[^\\n\\r\\x{2028}\\x{2029}]"),
            c => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

impl Rule {
    /// `buildCustomRoute`: the manifest regex, case-insensitive unless
    /// `caseSensitiveRoutes` (beforeFiles rewrites always are), with the
    /// keys `pathToRegexp` finds in `source`.
    pub fn compile(kind: RuleKind, spec: &RuleSpec, case_sensitive: bool) -> Result<Self, String> {
        let sensitive = case_sensitive && kind != RuleKind::BeforeFiles;
        let regex = js_regex(&spec.regex, !sensitive)?;
        let tokens = path_to_regexp::parse(&spec.source)
            .map_err(|error| format!("source {:?}: {error}", spec.source))?;
        let keys = path_to_regexp::keys(&tokens);
        let groups = regex.captures_len() - 1;
        if groups != keys.len() {
            return Err(format!(
                "source {:?}: its regex has {groups} groups for {} keys",
                spec.source,
                keys.len()
            ));
        }
        Ok(Self {
            kind,
            source: spec.source.clone(),
            regex,
            keys,
            has: has_conditions(&spec.has)?,
            missing: has_conditions(&spec.missing)?,
            destination: spec.destination.clone(),
            status: spec.status,
            headers: spec.headers.clone(),
            internal: spec.internal,
        })
    }

    /// Whether matching reads the request (`has` / `missing`).
    pub fn has_conditions(&self) -> bool {
        !self.has.is_empty() || !self.missing.is_empty()
    }

    /// `route.match(pathname)` then `matchHas`: the params, or `None`.
    /// An error when a regex cannot be evaluated ([`MatchError`]).
    pub fn matches(
        &self,
        pathname: &str,
        request: &RequestView<'_>,
    ) -> Result<Option<JsMap>, MatchError> {
        let error = |error| match_error(&self.source, error);
        // A plain match first: it runs on a DFA, captures need a slower
        // engine, and most requests match no rule.
        if !self.regex.is_match(pathname).map_err(error)? {
            return Ok(None);
        }
        let Some(captures) = self.regex.captures(pathname).map_err(error)? else {
            return Ok(None);
        };
        let mut params = path_to_regexp::params_from_captures(&captures, &self.keys, true);
        if !self.has.is_empty() || !self.missing.is_empty() {
            let Some(extra) = match_has(request, &self.has, &self.missing)? else {
                return Ok(None);
            };
            params.assign(&extra);
        }
        Ok(Some(params))
    }
}

/// `getMiddlewareRouteMatcher`: case-sensitive regexes with optional
/// conditions; a request matches when any matcher does.
#[derive(Debug)]
pub struct ProxyMatchers {
    matchers: Vec<(Regex, Vec<HasCondition>, Vec<HasCondition>)>,
}

impl ProxyMatchers {
    pub fn compile(specs: &[ProxyMatcher]) -> Result<Self, String> {
        let matchers = specs
            .iter()
            .map(|spec| {
                Ok((
                    js_regex(&spec.regexp, false)?,
                    has_conditions(&spec.has)?,
                    has_conditions(&spec.missing)?,
                ))
            })
            .collect::<Result<_, String>>()?;
        Ok(Self { matchers })
    }

    /// One pathname against the matchers (`getMiddlewareRouteMatcher`).
    ///
    /// Matchers are tried in order and the first match decides, as in Next.
    /// A matcher that cannot be evaluated is an error even when a later one
    /// would match: the answer must not depend on which matcher errs.
    pub fn matches_path(
        &self,
        pathname: &str,
        request: &RequestView<'_>,
    ) -> Result<bool, MatchError> {
        for (regex, has, missing) in &self.matchers {
            if !regex
                .is_match(pathname)
                .map_err(|error| match_error(regex.as_str(), error))?
            {
                continue;
            }
            if (has.is_empty() && missing.is_empty()) || match_has(request, has, missing)?.is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether some matcher's path pattern matches `pathname`, whatever its
    /// `has`/`missing` conditions (they depend on the request). `None` when
    /// a pattern cannot be evaluated. For static checks (`nextrs doctor`).
    pub fn path_may_match(&self, pathname: &str) -> Option<bool> {
        let mut matched = false;
        for (regex, _, _) in &self.matchers {
            matched |= regex.is_match(pathname).ok()?;
        }
        Some(matched)
    }

    /// resolve-routes: the pathname as routed, or its decoded form.
    pub fn matches(&self, pathname: &str, request: &RequestView<'_>) -> Result<bool, MatchError> {
        if self.matches_path(pathname, request)? {
            return Ok(true);
        }
        match decode_uri_component(pathname) {
            Some(decoded) if decoded != pathname => self.matches_path(&decoded, request),
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Next compiles routing regexes without `u`, so its class
    // escapes are ASCII (`\s` is JavaScript's set); Rust's are Unicode.
    #[test]
    fn class_escapes_have_javascript_meanings() {
        let m = |source: &str, text: &str| js_regex(source, false).unwrap().is_match(text).unwrap();
        // `/user/:id(\d+)`: an Arabic-Indic digit is not a digit to Next.
        assert!(m(r"^/user/(\d+)$", "/user/42"));
        assert!(!m(r"^/user/(\d+)$", "/user/\u{663}"));
        assert!(!m(r"^\w+$", "caf\u{e9}"));
        assert!(m(r"^\W$", "\u{e9}"));
        assert!(m(r"^\D$", "\u{663}"));
        assert!(m(r"^[\w-]+$", "a-b_9"));
        assert!(!m(r"^[\w-]+$", "\u{e9}"));
        assert!(m(r"^[^\d]$", "\u{663}"));
        assert!(m(r"^[\W]$", "\u{e9}"));
        assert!(!m(r"^[^\W]$", "\u{e9}"));
        // `\s`: U+FEFF is JavaScript whitespace, U+0085 is not.
        assert!(m(r"^\s$", "\u{feff}"));
        assert!(!m(r"^\s$", "\u{85}"));
        assert!(m(r"^\S$", "\u{85}"));
        assert!(m(r"^[\s]$", "\u{3000}"));
        // `\b` is an ASCII word boundary; `[\b]` is backspace.
        assert!(m(r"^caf\b", "caf\u{e9}"));
        assert!(!m(r"^caf\B", "caf\u{e9}"));
        assert!(m(r"^ab\B", "abc"));
        assert!(m(r"^[\b]$", "\u{8}"));
        // Escapes JavaScript reads as the plain character.
        assert!(m(r"^\p{L}$", "p{L}"));
        assert!(!m(r"^\p{L}$", "a"));
        assert!(m(r"^a\z$", "az"));
        assert!(m(r"^\Ab$", "Ab"));
        assert!(m(r"^\h$", "h"));
        assert!(m(r"^[\h]$", "h"));
        // The allowlist: everything else escaped is the character itself.
        assert!(m(r"^\g$", "g"));
        assert!(m(r"^\k$", "k"));
        // `\x{41}` is `x` repeated 41 times in JavaScript, not `A`.
        assert!(m(r"^\x{41}$", &"x".repeat(41)));
        assert!(!m(r"^\x{41}$", "A"));
        assert!(m(r"^\u{3}$", "uuu"));
        assert!(m(r"^\x41\u0042$", "AB"));
        assert!(m(r"^\xZ$", "xZ"));
        assert!(m(r"^\cJ$", "\n"));
        assert!(m(r"^\c1$", "\\c1"));
        assert!(m(r"^a\0$", "a\0"));
        // Review fixes: word-boundary escapes, legacy octal, class control
        // letters, class set syntax, dot, empty classes.
        assert!(m(r"^\<script\>$", "<script>"));
        assert!(!m(r"^\<script\>$", "script"));
        assert!(m(r"^a\012b$", "a\nb"));
        // Annex B: `\010` (three digits at most), then a literal `1`.
        assert!(m(r"^\0101$", "\u{8}1"));
        assert!(m(r"^\08$", "\08"));
        assert!(m(r"^\0400$", " 0"));
        assert!(m(r"^[\c1]$", "\u{11}"));
        assert!(!m(r"^[\c1]+$", "c1"));
        assert!(m(r"^[\c_]$", "\u{1f}"));
        assert!(m(r"^[a&&b]+$", "a&&b"));
        assert!(m(r"^[~~]$", "~"));
        assert!(m(r"^[[a]+$", "[a"));
        assert!(m(r"^[[a]]$", "a]"));
        assert!(!m(r"^a.b$", "a\rb"));
        assert!(!m(r"^a.b$", "a\u{2028}b"));
        assert!(m(r"^a.b$", "a\u{e9}b"));
        assert!(m(r"^[a.]$", "."));
        assert!(!m(r"^a[]b$", "ab"));
        assert!(m(r"^a[^]b$", "a\nb"));
        assert!(m(r"^[^a]$", "b"));
        assert!(!m(r"^[^a]$", "a"));
        assert!(m(r"^\q\y\E\Q\R\X\N$", "qyEQRXN"));
        assert!(m("^\\\u{e9}$", "\u{e9}"));
        assert!(m(r"^(?<n>a)\k<n>$", "aa"));
        assert!(m(r"^(a)\1$", "aa"));
        assert!(m(r"^\t\v\f$", "\t\x0B\x0C"));
        // Escaped backslashes and other escapes are untouched.
        assert!(m(r"^\\d$", "\\d"));
        assert!(m(r"^\/a\.b$", "/a.b"));
        assert!(m(r"^[\]\d]+$", "]1"));
        assert_eq!(js_classes(r"^\/(?:[^\/]+?)$"), r"^\/(?:[^\/]+?)$");
    }

    // The fail-open direction: a `missing` value with `\w` decided by Rust
    // that a Latin-1 value matches, skipped the proxy, and Next would not.
    #[test]
    fn missing_conditions_use_javascript_classes() {
        let condition =
            destination::HasCondition::new(HasKind::Header, Some("x-k"), Some(r"\w{3}")).unwrap();
        let value = condition.value.as_ref().unwrap();
        assert!(value.is_match("abc").unwrap());
        assert!(!value.is_match("\u{e9}\u{e9}\u{e9}").unwrap());
    }
    use crate::routing::query::Value;

    /// `fancy-regex` gives up on this pattern for a long run of `a`s.
    const RUNAWAY: &str = "((?!x)(?:a|a)*b)";

    fn header(value: &str) -> HasSpec {
        HasSpec {
            kind: "header".into(),
            key: Some("x-variant".into()),
            value: Some(value.into()),
        }
    }

    fn matcher(regexp: &str, has: Vec<HasSpec>, missing: Vec<HasSpec>) -> ProxyMatcher {
        ProxyMatcher {
            regexp: regexp.into(),
            original_source: None,
            has,
            missing,
        }
    }

    fn with_variant<T>(value: Option<&str>, f: impl FnOnce(&RequestView<'_>) -> T) -> T {
        let mut headers = JsMap::new();
        if let Some(value) = value {
            headers.insert("x-variant", Value::Str(value.into()));
        }
        let query = JsMap::new();
        f(&RequestView {
            headers: &headers,
            query: &query,
        })
    }

    fn runaway_path() -> String {
        format!("/{}", "a".repeat(40))
    }

    #[test]
    fn the_runaway_pattern_reaches_the_backtracking_limit() {
        // The premise of the tests below.
        let regex = js_regex(&format!("^\\/{RUNAWAY}$"), false).unwrap();
        assert!(regex.is_match(&runaway_path()).is_err());
        assert!(regex.is_match("/aab").unwrap());
        assert!(!regex.is_match("/x").unwrap());
    }

    #[test]
    fn a_proxy_matcher_error_is_an_error_not_a_miss() {
        let matchers =
            ProxyMatchers::compile(&[matcher(&format!("^\\/{RUNAWAY}$"), vec![], vec![])]).unwrap();
        with_variant(None, |view| {
            assert_eq!(matchers.matches("/aab", view), Ok(true));
            assert_eq!(matchers.matches("/other", view), Ok(false));
            let error = matchers.matches(&runaway_path(), view).unwrap_err();
            assert!(error.error.contains("backtrack"), "{error}");
        });
    }

    #[test]
    fn the_first_decided_proxy_match_wins_and_an_earlier_error_fails() {
        let runaway = matcher(&format!("^\\/{RUNAWAY}$"), vec![], vec![]);
        let everything = matcher("^\\/.*$", vec![], vec![]);
        with_variant(None, |view| {
            // A match before the matcher that errs: the proxy runs.
            let first = ProxyMatchers::compile(&[everything.clone(), runaway.clone()]).unwrap();
            assert_eq!(first.matches(&runaway_path(), view), Ok(true));
            // The error first: undecided, even though a later one matches.
            let second = ProxyMatchers::compile(&[runaway, everything]).unwrap();
            assert!(second.matches(&runaway_path(), view).is_err());
        });
    }

    #[test]
    fn proxy_conditions_that_cannot_be_evaluated_are_errors() {
        let has =
            ProxyMatchers::compile(&[matcher("^\\/p$", vec![header(RUNAWAY)], vec![])]).unwrap();
        let missing =
            ProxyMatchers::compile(&[matcher("^\\/p$", vec![], vec![header(RUNAWAY)])]).unwrap();
        let long = "a".repeat(40);
        with_variant(Some("aab"), |view| {
            assert_eq!(has.matches("/p", view), Ok(true));
            assert_eq!(missing.matches("/p", view), Ok(false));
        });
        with_variant(None, |view| {
            assert_eq!(has.matches("/p", view), Ok(false));
            assert_eq!(missing.matches("/p", view), Ok(true));
        });
        with_variant(Some(&long), |view| {
            assert!(has.matches("/p", view).is_err());
            assert!(missing.matches("/p", view).is_err());
            // Not evaluated at all when the path does not match.
            assert_eq!(has.matches("/q", view), Ok(false));
        });
    }

    #[test]
    fn config_rules_that_cannot_be_evaluated_are_errors() {
        let spec = |source: &str, regex: &str, missing: Vec<HasSpec>| RuleSpec {
            source: source.into(),
            regex: regex.into(),
            destination: Some("/login".into()),
            status: Some(307),
            headers: vec![],
            has: vec![],
            missing,
            internal: false,
        };
        let guard = Rule::compile(
            RuleKind::Redirect,
            &spec("/p", "^/p$", vec![header(RUNAWAY)]),
            false,
        )
        .unwrap();
        let long = "a".repeat(40);
        with_variant(Some("aab"), |view| {
            assert_eq!(guard.matches("/p", view), Ok(None));
        });
        with_variant(None, |view| {
            assert!(guard.matches("/p", view).unwrap().is_some());
        });
        with_variant(Some(&long), |view| {
            assert!(guard.matches("/p", view).is_err());
        });
        // The rule's own path regex.
        let path = Rule::compile(
            RuleKind::AfterFiles,
            &spec("/:slug", &format!("^\\/{RUNAWAY}$"), vec![]),
            false,
        )
        .unwrap();
        with_variant(None, |view| {
            assert!(path.matches("/aab", view).unwrap().is_some());
            assert!(path.matches(&runaway_path(), view).is_err());
        });
    }
}
