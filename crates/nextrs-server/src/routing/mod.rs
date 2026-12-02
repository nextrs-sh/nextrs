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
pub(crate) fn js_regex(source: &str, case_insensitive: bool) -> Result<Regex, String> {
    RegexBuilder::new(source)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|error| format!("regex {source:?}: {error}"))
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
