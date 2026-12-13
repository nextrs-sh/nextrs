//! Framework features the build uses, classified with the capability
//! matrix of `docs/compatibility.md`. Every classification assumes
//! `nextrs start --js-runtime embedded-v8`, the mode that runs the most;
//! what other flags change is reported with the runtime configuration.

use nextrs_adapter::{BuildInfo, Rendering, RouteKind, Runtime, Severity};

use super::report::{Category, Finding, Level, Support};
use super::{DOCS_COMPAT_GAPS, DOCS_COMPAT_MATRIX, DOCS_COMPAT_UNSUPPORTED, DOCS_SECURITY_PROXIES};

/// Adapter diagnostics these checks (and the runtime-configuration ones)
/// report themselves; the rest pass through unchanged.
pub const REPORTED_CODES: &[&str] = &[
    "javascript-required",
    "edge-runtime",
    "pages-router",
    "server-actions",
    "edge-server-actions",
    "isr",
    "proxy",
    "middleware",
    "skip-proxy-url-normalize",
    "routing-rules",
    "external-rewrites",
    "i18n",
    "i18n-app-router",
    "remote-images",
    "image-optimizer",
    "image-cache-handler",
    "next-og-image-response",
];

pub fn listed(items: &[String], limit: usize) -> String {
    let shown = items.len().min(limit);
    let mut text = items[..shown].join(", ");
    if items.len() > shown {
        text.push_str(&format!(" and {} more", items.len() - shown));
    }
    text
}

fn pages(info: &BuildInfo, keep: impl Fn(&nextrs_adapter::Route) -> bool) -> Vec<String> {
    info.routes
        .iter()
        .filter(|r| !r.internal && keep(r))
        .map(|r| r.page.clone())
        .collect()
}

/// `required-server-files.json#config.<key>`: the resolved next.config.
fn next_config(info: &BuildInfo, key: &str) -> Option<serde_json::Value> {
    let roots: Vec<_> = info.dist_dir.canonicalize().into_iter().collect();
    let text = super::fsread::read_contained(
        &info.dist_dir.join("required-server-files.json"),
        &roots,
        super::fsread::LARGE,
    )?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("config")?.get(key).cloned()
}

fn is_set(value: &Option<serde_json::Value>) -> bool {
    match value {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => false,
        Some(serde_json::Value::Object(map)) => !map.is_empty(),
        Some(serde_json::Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// The acknowledgments `nextrs start` asks for before it serves a build
/// without a feature it cannot apply, as given to Doctor.
#[derive(Debug, Clone, Copy, Default)]
pub struct Acknowledged {
    pub allow_unsupported: bool,
    pub skip_middleware: bool,
    pub ignore_skip_proxy_url_normalize: bool,
}

pub fn findings(info: &BuildInfo, ack: &Acknowledged) -> Vec<Finding> {
    let mut out = Vec::new();
    let diagnostic = |code: &str| info.diagnostics.iter().find(|d| d.code == code);
    let c = Category::Compatibility;

    // Routers.
    if info.routers.app {
        let app = pages(info, |r| matches!(r.kind, RouteKind::AppPage));
        let prerendered = pages(info, |r| {
            r.kind == RouteKind::AppPage && r.rendering == Rendering::Static
        });
        out.push(
            Finding::new(
                "NEXTRS-DOC-201",
                Level::Pass,
                c,
                "App Router detected",
                format!(
                    "{} App Router pages, {} fully prerendered (served from Rust).",
                    app.len(),
                    prerendered.len()
                ),
            )
            .support(Support::Supported)
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    if info.routers.pages {
        out.push(
            Finding::new(
                "NEXTRS-DOC-202",
                Level::Info,
                c,
                "Pages Router detected (experimental)",
                "Pages without data functions are served from Rust; getServerSideProps, \
                 getStaticProps, API routes and /_next/data run Next's compiled handlers in \
                 embedded V8.",
            )
            .support(Support::Experimental)
            .inspect_code("pages-router")
            .docs(DOCS_COMPAT_MATRIX),
        );
    }

    // Per-request rendering.
    let dynamic = pages(info, |r| {
        matches!(r.kind, RouteKind::AppPage | RouteKind::PagesPage)
            && r.rendering == Rendering::Dynamic
            && r.runtime == Runtime::Nodejs
    });
    if !dynamic.is_empty() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-203",
                Level::Info,
                c,
                format!("{} dynamic SSR pages (experimental)", dynamic.len()),
                format!(
                    "Rendered per request by Next's compiled handlers in embedded V8: {}.",
                    listed(&dynamic, 8)
                ),
            )
            .support(Support::Experimental)
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    let handlers = pages(info, |r| {
        matches!(r.kind, RouteKind::AppRoute | RouteKind::PagesApi)
            && r.rendering != Rendering::Static
            && r.runtime == Runtime::Nodejs
    });
    if !handlers.is_empty() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-204",
                Level::Info,
                c,
                format!(
                    "{} Route Handlers and API routes (experimental)",
                    handlers.len()
                ),
                format!("Run in embedded V8: {}.", listed(&handlers, 8)),
            )
            .support(Support::Experimental)
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    // Dynamic routes with prerendered params (generateStaticParams): the
    // listed params are served prerendered, others rendered by the
    // executor; the adapter leaves their rendering open.
    let static_params = pages(info, |r| {
        matches!(r.rendering, Rendering::Unknown { .. })
            && info.prerenders.iter().any(|p| p.route == r.page)
    });
    if !static_params.is_empty() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-223",
                Level::Info,
                c,
                format!(
                    "{} generateStaticParams routes (experimental)",
                    static_params.len()
                ),
                format!(
                    "Listed params are served prerendered; with embedded V8 other params render on \
                     their first request (or answer 404 with dynamicParams = false): {}.",
                    listed(&static_params, 6)
                ),
            )
            .support(Support::Experimental)
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    let uncertain: Vec<String> = info
        .routes
        .iter()
        .filter(|r| !r.internal && !static_params.contains(&r.page))
        .filter_map(|r| match &r.rendering {
            Rendering::Unknown { reason } => Some(format!("{} ({reason})", r.page)),
            _ => None,
        })
        .collect();
    if !uncertain.is_empty() {
        out.push(Finding::new(
            "NEXTRS-DOC-205",
            Level::Unknown,
            c,
            format!("Rendering of {} routes not determined", uncertain.len()),
            format!(
                "The build metadata does not settle how these render: {}.",
                listed(&uncertain, 5)
            ),
        ));
    }

    // Server Actions.
    if info.server_actions.count > 0 {
        out.push(
            Finding::new(
                "NEXTRS-DOC-206",
                Level::Info,
                c,
                format!(
                    "{} Server Actions detected (experimental)",
                    info.server_actions.count
                ),
                "Next's compiled action handler runs in embedded V8 (Node.js runtime only).",
            )
            .support(Support::Experimental)
            .inspect_code("server-actions")
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    if info.server_actions.edge_count > 0 {
        out.push(
            Finding::new(
                "NEXTRS-DOC-207",
                Level::Error,
                c,
                "Edge-runtime Server Actions",
                format!(
                    "{} Server Actions target the edge runtime, which NextRS does not run; \
                     nextrs start refuses this build.",
                    info.server_actions.edge_count
                ),
            )
            .support(Support::Unsupported)
            .inspect_code("edge-server-actions")
            .suggest("Move these actions to the Node.js runtime (remove runtime = 'edge').")
            .docs(DOCS_COMPAT_UNSUPPORTED),
        );
    }

    // ISR and Cache Components.
    let revalidated: Vec<String> = info
        .prerenders
        .iter()
        .filter(|p| p.revalidate.is_some())
        .map(|p| p.pathname.clone())
        .collect();
    if !revalidated.is_empty() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-208",
                Level::Info,
                c,
                format!(
                    "ISR on {} prerendered paths (experimental)",
                    revalidated.len()
                ),
                format!(
                    "Next's handler regenerates them in embedded V8 and stores them in the shared \
                     cache: {}.",
                    listed(&revalidated, 6)
                ),
            )
            .support(Support::Experimental)
            .inspect_code("isr")
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    let ppr = info.prerenders.iter().filter(|p| p.postponed).count();
    let cache_components = is_set(&next_config(info, "cacheComponents"));
    if ppr > 0 || cache_components {
        let mut message = String::new();
        if cache_components {
            message.push_str("cacheComponents is enabled. ");
        }
        if ppr > 0 {
            message.push_str(&format!("{ppr} Partial Prerendering shells. "));
        }
        message.push_str(
            "\"use cache\" and \"use cache: remote\" functions share one cache across isolates \
             (unless custom cacheHandlers replace it), \"use cache: private\" results stay in \
             their request as in next start, and Partial Prerendering shells are completed by \
             Next's handler.",
        );
        out.push(
            Finding::new(
                "NEXTRS-DOC-209",
                Level::Info,
                c,
                "Cache Components (experimental)",
                message,
            )
            .support(Support::Experimental)
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    if is_set(&next_config(info, "cacheHandler")) || is_set(&next_config(info, "cacheHandlers")) {
        out.push(
            Finding::new(
                "NEXTRS-DOC-210",
                Level::Warning,
                c,
                "Custom cache handlers (experimental)",
                "next.config sets cacheHandler or cacheHandlers. NextRS loads them (CommonJS or \
                 ES modules) in every isolate, refusing to start when one cannot load, so \
                 in-memory handler state is per isolate. Only the handler files and the local \
                 modules they require or import by a literal path, when the build traced them, \
                 are readable. A handler runs with NextRS's Node.js layer: clients that need TCP \
                 sockets (Redis, databases) need a --net-allow tcp:// rule.",
            )
            .support(Support::Experimental)
            .suggest(
                "Reach the handler's store over fetch or an allowed TCP destination, or keep \
                 --isolates 1 for an in-memory handler.",
            )
            .docs(DOCS_COMPAT_MATRIX),
        );
    }

    // Proxy and middleware.
    if let Some(proxy) = &info.proxy {
        out.push(
            Finding::new(
                "NEXTRS-DOC-211",
                Level::Info,
                c,
                "Node.js proxy (middleware) detected (experimental)",
                format!(
                    "Next's compiled proxy runs in embedded V8 before every matched request ({} \
                     matchers).",
                    proxy.matchers.len()
                ),
            )
            .support(Support::Experimental)
            .component(".next/server/middleware.js")
            .inspect_code("proxy")
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    // nextrs start refuses both unless each is acknowledged by name, on top
    // of --allow-unsupported. Acknowledged, the build starts, and the
    // feature's access checks do not apply: a warning, never a pass.
    if let Some(d) = diagnostic("middleware") {
        let skipped = ack.allow_unsupported && ack.skip_middleware;
        out.push(
            if skipped {
                Finding::new(
                    "NEXTRS-DOC-212",
                    Level::Warning,
                    c,
                    "Edge-runtime middleware skipped (--skip-middleware)",
                    format!(
                        "{}. With --allow-unsupported --skip-middleware, nextrs start serves every \
                         request without this middleware: any authorization, redirect or header \
                         it sets does not apply.",
                        d.message
                    ),
                )
            } else {
                Finding::new(
                    "NEXTRS-DOC-212",
                    Level::Error,
                    c,
                    "Edge-runtime middleware",
                    format!(
                        "{}; nextrs start refuses this build. It starts only with \
                         --allow-unsupported --skip-middleware, and then serves every request \
                         without the middleware.",
                        d.message
                    ),
                )
            }
            .support(Support::Unsupported)
            .component("--skip-middleware")
            .inspect_code(d.code)
            .suggest(
                "Use the Node.js proxy (proxy.ts, the Next.js 16 default) instead of edge \
                 middleware.",
            )
            .docs(DOCS_COMPAT_UNSUPPORTED),
        );
    }
    if let Some(d) = diagnostic("skip-proxy-url-normalize") {
        let ignored = ack.allow_unsupported && ack.ignore_skip_proxy_url_normalize;
        out.push(
            if ignored {
                Finding::new(
                    "NEXTRS-DOC-213",
                    Level::Warning,
                    c,
                    "skipProxyUrlNormalize ignored (--ignore-skip-proxy-url-normalize)",
                    format!(
                        "{}. With --allow-unsupported --ignore-skip-proxy-url-normalize, the \
                         proxy sees normalized URLs: a matcher written for the raw URL form does \
                         not run for those requests, and any authorization it performs is \
                         skipped.",
                        d.message
                    ),
                )
            } else {
                Finding::new(
                    "NEXTRS-DOC-213",
                    Level::Error,
                    c,
                    "skipProxyUrlNormalize with a proxy",
                    format!(
                        "{}; nextrs start refuses this build. It starts only with \
                         --allow-unsupported --ignore-skip-proxy-url-normalize, and then gives \
                         the proxy normalized URLs.",
                        d.message
                    ),
                )
            }
            .support(Support::Unsupported)
            .component("--ignore-skip-proxy-url-normalize")
            .inspect_code(d.code)
            .suggest(
                "Remove skipProxyUrlNormalize (skipMiddlewareUrlNormalize) from next.config, and \
                 write proxy matchers for normalized URLs.",
            )
            .docs(DOCS_COMPAT_UNSUPPORTED),
        );
    }

    // next.config rules.
    if info.routing.custom_count() > 0 {
        let redirects = info
            .routing
            .redirects
            .iter()
            .filter(|r| !r.internal)
            .count();
        let rewrites = info.routing.before_files.len()
            + info.routing.after_files.len()
            + info.routing.fallback.len();
        out.push(
            Finding::new(
                "NEXTRS-DOC-214",
                Level::Info,
                c,
                "next.config headers, redirects and rewrites (experimental)",
                format!(
                    "{} header rules, {redirects} redirects and {rewrites} rewrites, applied in \
                     Rust in next start's order.",
                    info.routing.headers.len() + info.routing.on_match_headers.len()
                ),
            )
            .support(Support::Experimental)
            .inspect_code("routing-rules")
            .docs(DOCS_COMPAT_MATRIX),
        );
    }

    // Images.
    if info.images.as_ref().is_some_and(|i| !i.disabled()) {
        out.push(
            Finding::new(
                "NEXTRS-DOC-215",
                Level::Info,
                c,
                "Image optimization (experimental)",
                "/_next/image is answered in Rust. AVIF/HEIF and JPEG-compressed TIFF sources are \
                 served unchanged, and PNG output is lossless.",
            )
            .support(Support::Experimental)
            .docs(DOCS_COMPAT_GAPS),
        );
    }
    if let Some(d) = diagnostic("image-cache-handler") {
        out.push(
            Finding::new(
                "NEXTRS-DOC-216",
                Level::Warning,
                c,
                "images.customCacheHandler is ignored",
                d.message.clone(),
            )
            .support(Support::Unsupported)
            .inspect_code(d.code)
            .suggest("Use --image-cache-dir for a persistent image cache.")
            .docs(DOCS_COMPAT_GAPS),
        );
    }

    // Edge runtime and interception routes.
    let edge = pages(info, |r| r.runtime == Runtime::Edge);
    if !edge.is_empty() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-217",
                Level::Error,
                c,
                format!("{} edge-runtime routes", edge.len()),
                format!(
                    "NextRS does not run the edge runtime; these routes answer 501: {}.",
                    listed(&edge, 8)
                ),
            )
            .support(Support::Unsupported)
            .inspect_code("edge-runtime")
            .suggest(
                "Build them for the Node.js runtime: remove export const runtime = 'edge' (App \
                 Router), or runtime: 'edge' from export const config (Pages Router).",
            )
            .docs(DOCS_COMPAT_UNSUPPORTED),
        );
    }
    if info.has_interception_routes() {
        let intercepting = pages(info, |r| r.page.contains("/(."));
        out.push(
            Finding::new(
                "NEXTRS-DOC-218",
                Level::Info,
                c,
                format!("{} interception routes (experimental)", intercepting.len()),
                format!(
                    "Soft navigations carrying Next-URL are rewritten to the intercepting route as \
                     next start rewrites them, and responses for paths that could be intercepted \
                     vary on Next-URL: {}.",
                    listed(&intercepting, 5)
                ),
            )
            .support(Support::Experimental)
            .docs(DOCS_COMPAT_MATRIX),
        );
    }

    if let Some(finding) = intercepting_paths_outside_the_proxy(info) {
        out.push(finding);
    }

    // next/og ImageResponse routes (request-time image generation).
    if let Some(d) = diagnostic("next-og-image-response") {
        out.push(
            Finding::new(
                "NEXTRS-DOC-225",
                Level::Warning,
                c,
                "next/og ImageResponse routes: no sharp, fonts from node_modules only",
                format!("{}.", d.message),
            )
            .support(Support::Experimental)
            .inspect_code(d.code)
            .suggest(
                "Read the fonts and images an ImageResponse needs from node_modules, fetch them \
                 (with a --net-allow rule for their host), or start with --allow-traced-files: \
                 project files such as assets/ read through process.cwd() are readable only with \
                 it, and only when the build's file traces list them.",
            )
            .docs(DOCS_COMPAT_GAPS),
        );
    }

    // i18n.
    if let Some(d) = diagnostic("i18n-app-router") {
        out.push(
            Finding::new(
                "NEXTRS-DOC-219",
                Level::Warning,
                c,
                "Next's i18n config with App Router routes (experimental)",
                format!("{}.", d.message),
            )
            .support(Support::Experimental)
            .inspect_code(d.code)
            .suggest("Use next-intl's middleware for App Router locale routing (no i18n config).")
            .docs(DOCS_COMPAT_MATRIX),
        );
    }
    // With App Router routes the warning above already reports the config.
    if let Some(d) = diagnostic("i18n")
        .filter(|d| d.severity == Severity::Unsupported || diagnostic("i18n-app-router").is_none())
    {
        out.push(if d.severity == Severity::Unsupported {
            Finding::new(
                "NEXTRS-DOC-219",
                Level::Error,
                c,
                "i18n config NextRS cannot read",
                format!("{}; nextrs start refuses this build.", d.message),
            )
            .support(Support::Unsupported)
            .inspect_code(d.code)
            .docs(DOCS_COMPAT_UNSUPPORTED)
        } else {
            Finding::new(
                "NEXTRS-DOC-219",
                Level::Info,
                c,
                "Next's i18n config (experimental)",
                d.message.clone(),
            )
            .support(Support::Experimental)
            .inspect_code(d.code)
            .docs(DOCS_COMPAT_MATRIX)
        });
    }

    // instrumentation.ts.
    if info.dist_dir.join("server/instrumentation.js").is_file() {
        out.push(
            Finding::new(
                "NEXTRS-DOC-222",
                Level::Info,
                c,
                "instrumentation.ts detected (experimental)",
                "register() runs once per isolate: N times with --isolates N.",
            )
            .support(Support::Experimental)
            .component(".next/server/instrumentation.js")
            .docs(DOCS_COMPAT_MATRIX),
        );
    }

    let blockers = out.iter().any(|f| f.level == Level::Error)
        || info
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Unsupported && !REPORTED_CODES.contains(&d.code));
    if !blockers {
        out.push(
            Finding::new(
                "NEXTRS-DOC-200",
                Level::Pass,
                c,
                "No known unsupported route features",
                "Nothing in the build metadata matches a feature NextRS refuses or answers 501 \
                 for. This is not proof of compatibility: only the routes NextRS's fixtures and \
                 certification applications use have been verified.",
            )
            .docs(DOCS_COMPAT_GAPS),
        );
    }
    out
}

/// A path-to-regexp source with every parameter replaced by `x`: a path
/// that the source's own pattern matches.
fn sample_path(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ':'
            && chars
                .peek()
                .is_some_and(|n| n.is_ascii_alphanumeric() || *n == '_')
        {
            while chars
                .peek()
                .is_some_and(|n| n.is_ascii_alphanumeric() || *n == '_')
            {
                chars.next();
            }
            // A custom pattern (`:id(\d+)`): skip the group; `x` may not
            // match it, so such a page is then sampled imprecisely (doctor
            // reports nothing rather than a wrong path).
            if chars.peek() == Some(&'(') {
                let mut depth = 0usize;
                for c in chars.by_ref() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            if chars.peek().is_some_and(|n| matches!(n, '+' | '*' | '?')) {
                chars.next();
            }
            out.push('x');
        } else {
            out.push(c);
        }
    }
    out
}

/// The proxy sees the path a client requests. An
/// intercepting route's own path can be requested directly (as with
/// `next start`); when the proxy's matcher covers the page a route
/// intercepts but not the intercepting route's path, a proxy that guards
/// the page does not run for those requests. Path patterns only: `has` and
/// `missing` conditions depend on the request.
fn intercepting_paths_outside_the_proxy(info: &BuildInfo) -> Option<Finding> {
    let proxy = info.proxy.as_ref()?;
    let matchers = nextrs_server::routing::ProxyMatchers::compile(&proxy.matchers).ok()?;
    let mut uncovered: Vec<String> = Vec::new();
    for rule in &info.routing.before_files {
        // As the server decides it (`isInterceptionRouteRewrite`): the first
        // condition's key is exactly `next-url`.
        let interception = rule
            .has
            .first()
            .is_some_and(|has| has.key.as_deref() == Some("next-url"));
        let Some(destination) = rule.destination.as_deref().filter(|_| interception) else {
            continue;
        };
        let page = sample_path(&rule.source);
        let intercepting = sample_path(destination);
        if matchers.path_may_match(&page) == Some(true)
            && matchers.path_may_match(&intercepting) == Some(false)
            && !uncovered.contains(&destination.to_owned())
        {
            uncovered.push(destination.to_owned());
        }
    }
    if uncovered.is_empty() {
        return None;
    }
    Some(
        Finding::new(
            "NEXTRS-DOC-224",
            Level::Warning,
            Category::Compatibility,
            format!(
                "{} intercepting route path(s) outside the proxy matcher",
                uncovered.len()
            ),
            format!(
                "The proxy matcher covers the pages these routes intercept but not the \
                 intercepting routes' own paths, which a client can request directly (as with \
                 next start): {}. A proxy that checks access to those pages does not run for \
                 such requests. Matching alone is not authorization; this check reads path \
                 patterns only.",
                listed(&uncovered, 5)
            ),
        )
        .support(Support::Experimental)
        .suggest(
            "Check authorization in the intercepting page or its layout, or add the \
             intercepting paths to the proxy matcher.",
        )
        .docs(DOCS_SECURITY_PROXIES),
    )
}

#[cfg(test)]
mod sample_path_tests {
    use super::sample_path;

    #[test]
    fn parameters_become_one_segment() {
        assert_eq!(sample_path("/photo/:nxtPid"), "/photo/x");
        assert_eq!(sample_path("/feed/(..)photo/:nxtPid"), "/feed/(..)photo/x");
        assert_eq!(sample_path("/docs/:nxtPslug+"), "/docs/x");
        assert_eq!(sample_path("/team/(.):nxtImember"), "/team/(.)x");
        // A custom group is skipped with its parameter.
        assert_eq!(sample_path("/photo/:id(\\d+)/raw"), "/photo/x/raw");
        assert_eq!(sample_path("/:locale(en|fr)/:rest*"), "/x/x");
    }
}
