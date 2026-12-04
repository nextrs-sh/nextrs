use std::path::PathBuf;

use serde::Serialize;

/// Everything NextRS knows about one `next build` output.
#[derive(Debug, Clone, Serialize)]
pub struct BuildInfo {
    pub project_dir: PathBuf,
    pub dist_dir: PathBuf,
    /// The workspace (monorepo) root this app was built in, derived from
    /// `required-server-files.json#relativeAppDir`: `project_dir` minus that
    /// relative path. `None` for a single-package project, or when the
    /// served directory does not end with `relativeAppDir`. Package managers
    /// with workspaces (pnpm, npm, Yarn) install packages into
    /// `<workspace root>/node_modules`; `output: 'standalone'` reproduces the
    /// same layout under `.next/standalone`.
    pub workspace_root: Option<PathBuf>,
    pub build_id: String,
    pub next_version: Option<DetectedVersion>,
    pub source: MetadataSource,
    pub routers: Routers,
    pub config: RoutingConfig,
    pub rsc: RscConfig,
    pub routes: Vec<Route>,
    pub prerenders: Vec<Prerender>,
    /// `.next/static`, served under `/_next/static/`.
    pub static_dir: PathBuf,
    /// `<project>/public`, when present.
    pub public_dir: Option<PathBuf>,
    pub server_actions: ServerActionsInfo,
    /// `next.config` headers, redirects and rewrites, as Next compiled them
    /// into `routes-manifest.json` (including its internal trailing-slash
    /// redirects).
    pub routing: RoutingRules,
    /// The compiled Node.js `proxy.ts` (or `middleware.ts`), when the build
    /// has one.
    pub proxy: Option<ProxyInfo>,
    /// `images-manifest.json` (absent from very old or exported builds).
    pub images: Option<crate::ImagesConfig>,
    /// What the Pages Router needs beyond its routes and prerenders.
    pub pages_router: PagesRouterInfo,
    /// A deployment-adapter build: every file the adapter reported as a
    /// stored prerender (fallback shells included).
    #[serde(skip)]
    pub adapter_stored_files: Vec<PathBuf>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Pages Router build output besides routes and prerenders.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PagesRouterInfo {
    /// `pages/_error.js`: renders an error status that has no page of its
    /// own (next start's last resort in renderErrorToResponse).
    pub error_entry: Option<PathBuf>,
    /// routes-manifest `dataRoutes`, in manifest order: the
    /// `/_next/data/<build id>/<page>.json` endpoints of pages with
    /// `getStaticProps` or `getServerSideProps`.
    pub data_routes: Vec<DataRoute>,
    /// Pages with `getStaticProps` (static generation): next start answers
    /// methods other than GET and HEAD with 405 before rendering them.
    pub ssg_pages: Vec<String>,
    /// `pages/404.js`: a custom 404 page with `getStaticProps` (with Next's
    /// i18n config, how a 404 page is localized). next start renders it
    /// through its handler; a 404 without data functions is a stored HTML
    /// file instead.
    pub not_found_entry: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DataRoute {
    /// The page, e.g. `/books/[id]`.
    pub page: String,
    /// `dataRouteRegex`, matched against the pathname without basePath.
    pub regex: String,
    pub dynamic: bool,
}

/// The rule lists `next start`'s router applies, in its order.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RoutingRules {
    /// `routes-manifest.json#caseSensitive` (`experimental.caseSensitiveRoutes`).
    pub case_sensitive: bool,
    pub headers: Vec<RuleSpec>,
    pub redirects: Vec<RuleSpec>,
    pub before_files: Vec<RuleSpec>,
    pub after_files: Vec<RuleSpec>,
    pub fallback: Vec<RuleSpec>,
    /// Headers applied only when a route or file matched.
    pub on_match_headers: Vec<RuleSpec>,
    /// `experimental.proxyTimeout` for external rewrites, in milliseconds:
    /// how long next start's proxy waits for the upstream (httpxy's
    /// `proxyTimeout`, default 30 s; `0` also means 30 s). `None` when the
    /// config sets it to `null` (no limit).
    pub proxy_timeout_ms: Option<u64>,
}

/// next start's `proxyTimeout || 30000`.
pub const DEFAULT_PROXY_TIMEOUT_MS: u64 = 30_000;

impl RoutingRules {
    /// Rules a developer wrote (not Next's internal trailing-slash ones).
    pub fn custom_count(&self) -> usize {
        self.headers.len()
            + self.redirects.iter().filter(|r| !r.internal).count()
            + self.before_files.len()
            + self.after_files.len()
            + self.fallback.len()
            + self.on_match_headers.len()
    }
}

/// One header, redirect or rewrite rule from `routes-manifest.json`.
#[derive(Debug, Clone, Serialize)]
pub struct RuleSpec {
    pub source: String,
    /// The regex Next generated for `source`.
    pub regex: String,
    pub destination: Option<String>,
    /// Redirects: the status (`permanent` already resolved by Next).
    pub status: Option<u16>,
    /// Header rules: the headers to set.
    pub headers: Vec<(String, String)>,
    pub has: Vec<HasSpec>,
    pub missing: Vec<HasSpec>,
    /// Added by Next itself (trailing-slash redirects).
    pub internal: bool,
}

/// A `has` / `missing` condition.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HasSpec {
    /// `header`, `cookie`, `query` or `host`.
    pub kind: String,
    pub key: Option<String>,
    pub value: Option<String>,
}

/// Next's compiled Node.js proxy.
#[derive(Debug, Clone, Serialize)]
pub struct ProxyInfo {
    /// `.next/server/middleware.js`.
    pub entry: PathBuf,
    /// From `functions-config-manifest.json#functions["/_middleware"]`.
    pub matchers: Vec<ProxyMatcher>,
    /// `experimental.proxyClientMaxBodySize` in bytes (Next's default 10 MB):
    /// how much of a request body the proxy and the route both receive.
    pub client_max_body_size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProxyMatcher {
    /// Matched case-sensitively against the pathname.
    pub regexp: String,
    pub original_source: Option<String>,
    pub has: Vec<HasSpec>,
    pub missing: Vec<HasSpec>,
}

/// Next's default `proxyClientMaxBodySize` (10 MB).
pub const DEFAULT_PROXY_BODY_LIMIT: u64 = 10 * 1024 * 1024;

/// Server Actions in the build, and the `experimental.serverActions`
/// options Next's action handler enforces at runtime.
#[derive(Debug, Clone, Serialize)]
pub struct ServerActionsInfo {
    /// Node.js-runtime actions in `server-reference-manifest.json`.
    pub count: usize,
    /// Edge-runtime actions (not run by NextRS).
    pub edge_count: usize,
    /// `bodySizeLimit` in bytes, parsed as Next parses it (the `bytes`
    /// package: 1 MB = 1024 * 1024). Next's default is 1 MB.
    pub body_size_limit: u64,
    /// The configured value, when not the default.
    pub body_size_limit_config: Option<String>,
    pub allowed_origins: Vec<String>,
}

impl Default for ServerActionsInfo {
    fn default() -> Self {
        Self {
            count: 0,
            edge_count: 0,
            body_size_limit: DEFAULT_ACTION_BODY_LIMIT,
            body_size_limit_config: None,
            allowed_origins: Vec::new(),
        }
    }
}

/// Next's default `serverActions.bodySizeLimit` ("1 MB").
pub const DEFAULT_ACTION_BODY_LIMIT: u64 = 1024 * 1024;

/// Parses a size the way the `bytes` npm package does (`500kb`, `2mb`,
/// `1.5 GB`, a plain number of bytes). Returns `None` for what it rejects.
pub fn parse_byte_size(value: &str) -> Option<u64> {
    let value = value.trim();
    let split = value
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '+'))
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let number: f64 = number.parse().ok()?;
    let multiplier: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "kb" => 1024.0,
        "mb" => 1024.0 * 1024.0,
        "gb" => 1024.0 * 1024.0 * 1024.0,
        "tb" => 1024f64.powi(4),
        "pb" => 1024f64.powi(5),
        _ => return None,
    };
    (number.is_finite() && number >= 0.0).then(|| (number * multiplier).floor() as u64)
}

impl BuildInfo {
    /// Stored responses `next build` wrote under `server/route-cache` (a
    /// build made with a deployment adapter keeps its prerenders there),
    /// with their `.meta` files: the build's own output, which Next's cache
    /// may seed from, unlike files a running server wrote there later.
    pub fn route_cache_files(&self) -> Vec<PathBuf> {
        let root = self.dist_dir.join("server/route-cache");
        let mut files: Vec<PathBuf> = self
            .adapter_stored_files
            .iter()
            .filter(|f| f.starts_with(&root))
            .flat_map(|f| [f.clone(), f.with_extension("meta")])
            .collect();
        for prerender in &self.prerenders {
            let stored = [&prerender.html, &prerender.rsc, &prerender.data]
                .into_iter()
                .flatten()
                .chain(prerender.segments.iter().map(|(_, s)| s));
            for response in stored {
                if response.file.starts_with(&root) {
                    files.push(response.file.clone());
                    files.push(response.file.with_extension("meta"));
                }
            }
        }
        files.sort();
        files.dedup();
        files
    }

    pub fn prerender(&self, pathname: &str) -> Option<&Prerender> {
        self.prerenders.iter().find(|p| p.pathname == pathname)
    }

    pub fn route(&self, page: &str) -> Option<&Route> {
        self.routes.iter().find(|r| r.page == page)
    }

    /// Whether the build has interception routes (`(.)`, `(..)`,
    /// `(...)` segments).
    pub fn has_interception_routes(&self) -> bool {
        self.routes.iter().any(|route| route.page.contains("/(."))
    }

    pub fn has_unsupported(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Unsupported)
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DetectedVersion {
    pub version: String,
    /// Which file the version was read from.
    pub source: String,
}

/// Where route metadata came from.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MetadataSource {
    /// `.next/nextrs/build-output.json`, written by `@nextrs/next-adapter`
    /// through the public Deployment Adapter API (`NextAdapter.onBuildComplete`).
    AdapterApi,
    /// Undocumented manifests in `.next` (`routes-manifest.json`, ...).
    InternalManifests,
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct Routers {
    pub app: bool,
    pub pages: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RoutingConfig {
    pub base_path: String,
    /// `assetPrefix` when it is a path (`/cdn`), without a trailing slash,
    /// as next start's base server keeps it; empty otherwise (an absolute
    /// URL never prefixes a request path). With `i18n`, router-server
    /// strips it before locale normalisation, as it strips `basePath`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub asset_prefix: String,
    pub trailing_slash: bool,
    /// Next's `i18n` config, as `next build` recorded it.
    pub i18n: Option<I18nConfig>,
    pub powered_by_header: bool,
    pub generate_etags: bool,
    /// `skipProxyUrlNormalize` (formerly `skipMiddlewareUrlNormalize`).
    pub skip_proxy_url_normalize: bool,
    /// `compress` (default `true`): next start's router-server compresses
    /// responses unless the config sets it to `false`.
    pub compress: bool,
    /// The deployment ID options next start's base server reads.
    pub deployment: DeploymentConfig,
    /// `experimental.validateRSCRequestHeaders: false`: next start then
    /// answers RSC requests without checking their `_rsc` parameter
    /// (default: it redirects a mismatch with 307).
    pub skip_rsc_header_validation: bool,
    /// A legacy `cacheHandler` is configured: it replaces next start's
    /// file-system cache, so the build's prerendered pages are not read
    /// from disk (Next's handler renders them on their first request and
    /// stores them in the custom handler).
    pub custom_cache_handler: bool,
}

/// `deploymentId` and the options that change how next start uses it
/// (`base-server.js`), from `required-server-files.json#config`.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DeploymentConfig {
    /// `deploymentId` (also set by `NEXT_DEPLOYMENT_ID` at build time).
    /// `None` when absent or empty.
    pub id: Option<String>,
    /// `experimental.useSkewCookie`: the ID travels in a `__vdpl` cookie
    /// (a header rule Next writes) and next start's own ID is empty.
    pub use_skew_cookie: bool,
    /// `experimental.runtimeServerDeploymentId`: next start takes the ID
    /// from `NEXT_DEPLOYMENT_ID` when it starts, and refuses to start
    /// without it.
    pub runtime_server_id: bool,
    /// `supportsImmutableAssets`: asset URLs carry no `?dpl=` token.
    pub supports_immutable_assets: bool,
}

/// The environment variable next start's base server writes its
/// deployment ID to (and, with `runtimeServerDeploymentId`, reads it from).
pub const DEPLOYMENT_ID_ENV: &str = "NEXT_DEPLOYMENT_ID";

impl DeploymentConfig {
    /// Reads the options from `required-server-files.json#config`.
    pub(crate) fn from_config(config: Option<&serde_json::Value>) -> Self {
        let experimental = config.and_then(|c| c.get("experimental"));
        let flag = |value: Option<&serde_json::Value>| {
            value.and_then(serde_json::Value::as_bool).unwrap_or(false)
        };
        Self {
            id: config
                .and_then(|c| c.get("deploymentId"))
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            use_skew_cookie: flag(experimental.and_then(|e| e.get("useSkewCookie"))),
            runtime_server_id: flag(experimental.and_then(|e| e.get("runtimeServerDeploymentId"))),
            supports_immutable_assets: flag(config.and_then(|c| c.get("supportsImmutableAssets"))),
        }
    }

    /// base-server's `this.deploymentId`, which it also assigns to
    /// `process.env.NEXT_DEPLOYMENT_ID` (an empty string without one):
    /// the runtime environment's value with `runtimeServerDeploymentId`
    /// (an error when it is missing, as next start throws), else empty
    /// with `useSkewCookie`, else `deploymentId`.
    pub fn server_id(&self, runtime_env: Option<&str>) -> Result<String, String> {
        if self.runtime_server_id {
            return match runtime_env {
                Some(id) if !id.is_empty() => Ok(id.to_owned()),
                _ => Err(format!(
                    "process.env.{DEPLOYMENT_ID_ENV} is missing but runtimeServerDeploymentId \
                     is enabled (pass it with --js-env {DEPLOYMENT_ID_ENV})"
                )),
            };
        }
        if self.use_skew_cookie {
            return Ok(String::new());
        }
        Ok(self.id.clone().unwrap_or_default())
    }
}

/// Next's `i18n` config (`routes-manifest.json#i18n`, the same object as
/// `required-server-files.json#config.i18n`).
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct I18nConfig {
    /// In Next's order: it moves the default locale to the front.
    pub locales: Vec<String>,
    pub default_locale: String,
    /// `localeDetection` (`false` turns off the redirect from `/`).
    #[serde(default = "detection_default")]
    pub locale_detection: bool,
    #[serde(default)]
    pub domains: Vec<DomainLocale>,
}

fn detection_default() -> bool {
    true
}

/// Next's `normalizeLocalePath` (shared/lib/i18n/normalize-locale-path.js):
/// the first path segment, compared without case (and not percent-decoded),
/// names one of `locales`. Returns the path without it (`/` when nothing is
/// left) and the locale as configured. Exact for paths that start with a
/// slash, the only ones routing passes.
pub fn normalize_locale_path<'p, 'l>(
    pathname: &'p str,
    locales: &'l [String],
) -> (&'p str, Option<&'l str>) {
    // `pathname.split('/', 2)[1]`: between the first and the second slash.
    let Some(slash) = pathname.find('/') else {
        return (pathname, None);
    };
    let after = &pathname[slash + 1..];
    let segment = after.split('/').next().unwrap_or_default();
    if segment.is_empty() {
        return (pathname, None);
    }
    let lower = segment.to_lowercase();
    let Some(locale) = locales.iter().find(|l| l.to_lowercase() == lower) else {
        return (pathname, None);
    };
    // `pathname.slice(detectedLocale.length + 1) || '/'`.
    let rest = &pathname[(slash + 1 + segment.len()).min(pathname.len())..];
    (
        if rest.is_empty() { "/" } else { rest },
        Some(locale.as_str()),
    )
}

/// One `i18n.domains` entry.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DomainLocale {
    /// A hostname, possibly with a port (Next ignores the port).
    pub domain: String,
    pub default_locale: String,
    #[serde(default)]
    pub locales: Vec<String>,
    /// Redirects to this domain use `http` instead of `https`.
    #[serde(default)]
    pub http: bool,
}

impl I18nConfig {
    /// Parses Next's recorded config; `None` for `null`.
    pub fn from_value(value: &serde_json::Value) -> Result<Option<Self>, String> {
        if value.is_null() {
            return Ok(None);
        }
        let config: Self = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        if config.locales.is_empty() || !config.locales.contains(&config.default_locale) {
            return Err("defaultLocale must be one of locales".into());
        }
        Ok(Some(config))
    }
}

/// RSC request/response conventions from `routes-manifest.json#rsc`.
#[derive(Debug, Clone, Serialize)]
pub struct RscConfig {
    pub header: String,
    pub vary_header: String,
    pub prefetch_header: String,
    pub content_type: String,
    pub suffix: String,
    pub segment_prefetch_header: String,
    pub segment_suffix: String,
    pub segment_dir_suffix: String,
}

impl Default for RscConfig {
    fn default() -> Self {
        Self {
            header: "rsc".into(),
            vary_header:
                "rsc, next-router-state-tree, next-router-prefetch, next-router-segment-prefetch"
                    .into(),
            prefetch_header: "next-router-prefetch".into(),
            content_type: "text/x-component".into(),
            suffix: ".rsc".into(),
            segment_prefetch_header: "next-router-segment-prefetch".into(),
            segment_suffix: ".segment.rsc".into(),
            segment_dir_suffix: ".segments".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Route {
    /// Route as written in the app, e.g. `/books/[id]`.
    pub page: String,
    pub kind: RouteKind,
    pub rendering: Rendering,
    pub runtime: Runtime,
    /// Compiled server entry, e.g. `.next/server/app/books/[id]/page.js`.
    pub entry: Option<PathBuf>,
    pub matcher: Matcher,
    /// Framework-provided routes such as `/_not-found`.
    pub internal: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RouteKind {
    AppPage,
    AppRoute,
    PagesPage,
    PagesApi,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Rendering {
    /// Fully prerendered; no request-time compute.
    Static,
    /// Prerendered, regenerated in the background after `seconds` (ISR).
    Revalidated { seconds: u64 },
    /// Rendered per request by the server bundle.
    Dynamic,
    /// The metadata does not settle the classification.
    Unknown { reason: String },
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Runtime {
    Nodejs,
    Edge,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Matcher {
    /// Matches one pathname (with or without a trailing slash).
    Exact { pathname: String },
    /// Next.js-generated regex with named groups for the route params.
    Pattern { regex: String, params: Vec<String> },
}

/// One prerendered URL and its stored responses.
#[derive(Debug, Clone, Serialize)]
pub struct Prerender {
    pub pathname: String,
    /// Route the prerender was produced from, e.g. `/`.
    pub route: String,
    pub status: u16,
    pub revalidate: Option<u64>,
    pub html: Option<StoredResponse>,
    pub rsc: Option<StoredResponse>,
    /// Segment prefetch responses keyed by segment path, e.g. `/_tree`.
    pub segments: Vec<(String, StoredResponse)>,
    /// A Partial Prerendering shell: the stored HTML is incomplete, and
    /// Next's handler resumes its dynamic parts on every request.
    #[serde(default)]
    pub postponed: bool,
    /// Pages Router output: a page without data functions (`pages/x.html`,
    /// `data` None) or a `getStaticProps` page (`data` is its JSON).
    #[serde(default)]
    pub pages: bool,
    /// Pages Router page data (`.json`), served for `/_next/data` requests.
    #[serde(default)]
    pub data: Option<StoredResponse>,
    /// With Next's i18n config: the locale this output is for (`pathname`
    /// then starts with it, as Next keys the output).
    #[serde(default)]
    pub locale: Option<String>,
}

impl Prerender {
    pub fn segment(&self, path: &str) -> Option<&StoredResponse> {
        self.segments
            .iter()
            .find(|(segment, _)| segment == path)
            .map(|(_, response)| response)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredResponse {
    pub file: PathBuf,
    /// Lowercased header names; repeated names are separate entries.
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Info,
    Warning,
    /// The build uses something NextRS cannot serve correctly yet.
    Unsupported,
}

#[cfg(test)]
mod tests {
    use super::parse_byte_size;

    /// The `bytes` package's parse, as Next uses it for bodySizeLimit.
    #[test]
    fn byte_sizes_parse_as_next_parses_them() {
        assert_eq!(parse_byte_size("1mb"), Some(1024 * 1024));
        assert_eq!(parse_byte_size("1 MB"), Some(1024 * 1024));
        assert_eq!(parse_byte_size("500kb"), Some(500 * 1024));
        assert_eq!(parse_byte_size("1.5gb"), Some(1024 * 1024 * 1536));
        assert_eq!(parse_byte_size("2048"), Some(2048));
        assert_eq!(parse_byte_size("10b"), Some(10));
        assert_eq!(parse_byte_size("ten mb"), None);
        assert_eq!(parse_byte_size("5 parsecs"), None);
    }
}
