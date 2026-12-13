mod doctor;
mod env_files;

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use nextrs_adapter::{
    BuildInfo, DEPLOYMENT_ID_ENV, InspectOptions, Matcher, MetadataSource, Rendering, RouteKind,
    Runtime, Severity,
};
use nextrs_runtime::{
    AddrRange, AllowRule, CacheConfig, Executor, ExecutorConfig, Limits, NetworkConfig,
    NetworkLimits, NetworkPolicy, Scheme, SocketLimits,
};
use nextrs_server::{
    ForwardedHeaders, HttpMetrics, MetricsSources, ReclaimPolicy, ReclaimStats, ServeOptions,
    ServerOptions,
};

#[derive(Parser)]
#[command(
    name = "nextrs",
    version,
    about = "Experimental Rust runtime for Next.js build output"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Log line format on stderr: text, or json (one object per line, for
    /// log collectors). NEXTRS_LOG_FORMAT sets the default. Levels and
    /// targets come from RUST_LOG (default nextrs=info).
    // The display slot it had before `doctor` was added (clap numbers
    // subcommands and this global option together), so `nextrs start
    // --help` keeps its order.
    #[arg(long, global = true, value_enum, display_order = 2)]
    log_format: Option<LogFormat>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum LogFormat {
    Text,
    Json,
}

#[derive(Subcommand)]
// Parsed once at startup; the size difference costs nothing.
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Report what a `next build` output contains and what NextRS can serve.
    Inspect {
        /// Next.js project directory (or its `.next` directory).
        path: PathBuf,
        /// Print the full inspection as JSON.
        #[arg(long)]
        json: bool,
        /// Read internal manifests even if adapter output is present.
        #[arg(long)]
        ignore_adapter_output: bool,
    },
    /// Serve a build. Prerendered output is served from Rust; dynamic routes
    /// need `--js-runtime embedded-v8`, or they answer 501.
    Start {
        path: PathBuf,
        /// Address to bind. Defaults to loopback: this is experimental software.
        #[arg(long, default_value = "127.0.0.1")]
        host: IpAddr,
        #[arg(long, short, default_value_t = 3000)]
        port: u16,
        /// Start even if the build uses features NextRS cannot apply. They are
        /// skipped, not implemented, and each is logged at error level. Edge
        /// middleware and skipProxyUrlNormalize also need their own flag.
        #[arg(long)]
        allow_unsupported: bool,
        /// With --allow-unsupported: start even though the build's
        /// edge-runtime middleware will not run. Every request is then
        /// served without it, so any authorization it performs is skipped.
        #[arg(long, requires = "allow_unsupported")]
        skip_middleware: bool,
        /// With --allow-unsupported: start even though the build sets
        /// skipProxyUrlNormalize, which NextRS does not apply. The proxy then
        /// sees normalized URLs, so a matcher written for the raw form does
        /// not run for those requests and any authorization it performs is
        /// skipped.
        #[arg(long, requires = "allow_unsupported")]
        ignore_skip_proxy_url_normalize: bool,
        #[arg(long)]
        ignore_adapter_output: bool,
        /// How to execute dynamic routes.
        #[arg(long, value_enum, default_value_t = JsRuntime::None)]
        js_runtime: JsRuntime,
        /// Host environment variable to expose to JavaScript (repeatable).
        /// Nothing else is inherited; NODE_ENV is always "production".
        #[arg(long = "js-env", value_name = "NAME")]
        js_env: Vec<String>,
        /// Load the project's .env.production.local, .env.local,
        /// .env.production and .env into process.env, as next start does
        /// (same precedence and $NAME expansion). Values passed with
        /// --js-env win. Other host variables are still not exposed. Files
        /// must be regular files inside the project. Off by default.
        #[arg(long)]
        load_env: bool,
        /// Let JavaScript read the project files the build's output file
        /// traces (*.nft.json) list as read at runtime, such as a font a
        /// next/og route reads from the project: single regular data files
        /// (fonts, images, documents, data, certificates) inside the
        /// project only; never directories, env files, dotfiles, private
        /// keys, code or configuration formats. Off by default.
        #[arg(long)]
        allow_traced_files: bool,
        #[command(flatten)]
        limits: LimitArgs,
        #[command(flatten)]
        resources: ResourceArgs,
        #[command(flatten)]
        net: NetArgs,
        #[command(flatten)]
        cache: CacheArgs,
        #[command(flatten)]
        proxy: ProxyArgs,
        #[command(flatten)]
        images: ImageArgs,
    },
    /// Check, without running anything, whether a Next.js project and its
    /// production build suit NextRS. Exit 0: no confirmed blockers (not a
    /// guarantee of compatibility); 1: blockers (with --strict, warnings
    /// too); 2: invalid arguments or the check could not run.
    Doctor(doctor::DoctorArgs),
}

/// `/_next/image`: transformations in Rust, a bounded pool, a cache.
#[derive(clap::Args)]
#[command(next_help_heading = "Image optimization")]
struct ImageArgs {
    /// Image transformations running at once, each on its own thread.
    /// Default: half the CPUs.
    #[arg(long, value_name = "N")]
    image_concurrency: Option<usize>,
    /// Transformations that may wait for a thread; beyond this, 503.
    #[arg(long, value_name = "N", default_value_t = 64)]
    image_max_queued: usize,
    /// Larger source images (width x height) are served unchanged, as next
    /// start does when sharp refuses them. The build's
    /// experimental.imgOptMaxInputPixels applies when lower.
    #[arg(long, value_name = "PIXELS", default_value_t = 64_000_000)]
    image_max_input_pixels: u64,
    /// Longest transformation; then the source is served unchanged.
    /// Default: the build's experimental.imgOptTimeoutInSeconds (7).
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds)]
    image_timeout: Option<f64>,
    /// Memory image transformations may hold at once. Each reserves what
    /// its source's header says it will allocate before it starts; work
    /// larger than the whole budget is served unchanged. Default: 1024, or
    /// a quarter of a container's memory limit when that is less. One
    /// decode may allocate at most this much (and at most 512 MiB).
    #[arg(long, value_name = "MIB")]
    image_memory_budget: Option<u64>,
    /// Source image bytes held in memory at once (downloading, waiting,
    /// being transformed); beyond it, new image work answers 503. Default:
    /// 512, or an eighth of a container's memory limit when that is less.
    #[arg(long, value_name = "MIB")]
    image_source_budget: Option<u64>,
    /// glibc's mmap threshold: allocations of at least this many KiB are
    /// returned to the system when freed (image buffers otherwise stay
    /// resident in malloc's arenas). 0 leaves glibc's adaptive default;
    /// MALLOC_MMAP_THRESHOLD_ or GLIBC_TUNABLES take precedence.
    #[arg(long, value_name = "KIB", default_value_t = 1024)]
    malloc_mmap_threshold: usize,
    /// Persist optimized images in this directory (created with mode
    /// 0700; outside the project). Without it they are cached in memory.
    #[arg(long, value_name = "DIR")]
    image_cache_dir: Option<PathBuf>,
    /// Optimized image bytes kept in memory. Default: 64, or a sixteenth
    /// of a container's memory limit when that is less.
    #[arg(long, value_name = "MIB")]
    image_cache_max_memory: Option<u64>,
    /// Optimized image bytes kept on disk (with --image-cache-dir); the
    /// build's images.maximumDiskCacheSize applies when lower.
    #[arg(long, value_name = "MIB", default_value_t = 1024)]
    image_cache_max_disk: u64,
}

/// The image optimizer's memory figures: what its budgets and one decode
/// may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageBudgets {
    memory: u64,
    source: u64,
    decode: u64,
    /// Optimized images kept in memory.
    cache: u64,
    /// A default was lowered to fit a container's memory limit.
    clamped: bool,
}

/// The image budgets: the flags as given (MiB), else the defaults, lowered
/// under a container memory limit below the machine's memory to a quarter
/// (transformations), an eighth (sources) and a sixteenth (the in-memory
/// cache of optimized images) of it. One decode may never
/// allocate more than the memory budget. Work above the memory budget is
/// served unchanged and sources above the source budget answer 503, so a
/// lower default trades optimisation for staying inside the container.
fn image_budgets(
    memory_mib: Option<u64>,
    source_mib: Option<u64>,
    cache_mib: Option<u64>,
    container_limit: Option<u64>,
    physical: Option<u64>,
    defaults: &nextrs_server::ImageOptions,
) -> ImageBudgets {
    let mib = |value: u64| value.max(1).saturating_mul(1024 * 1024);
    let container = container_limit.filter(|l| physical.is_none_or(|p| *l < p));
    let mut clamped = false;
    let mut default = |given: Option<u64>, default: u64, share: u64| match given {
        Some(value) => mib(value),
        None => match container.map(|c| (c / share).max(1024 * 1024)) {
            Some(fit) if fit < default => {
                clamped = true;
                fit
            }
            _ => default,
        },
    };
    let memory = default(memory_mib, defaults.memory_budget, 4);
    let source = default(source_mib, defaults.source_budget, 8);
    let cache = default(cache_mib, defaults.cache.max_memory_bytes, 16);
    ImageBudgets {
        memory,
        source,
        decode: defaults.max_decode_bytes.min(memory),
        cache,
        clamped,
    }
}

impl ImageArgs {
    fn options(
        &self,
        network: Option<NetworkConfig>,
        project_dir: &std::path::Path,
    ) -> Result<nextrs_server::ImageOptions, Box<dyn std::error::Error>> {
        self.options_with(
            network,
            project_dir,
            nextrs_runtime::CgroupMemory::current().and_then(|m| m.limit),
            nextrs_runtime::physical_memory(),
        )
    }

    fn options_with(
        &self,
        network: Option<NetworkConfig>,
        project_dir: &std::path::Path,
        container_limit: Option<u64>,
        physical: Option<u64>,
    ) -> Result<nextrs_server::ImageOptions, Box<dyn std::error::Error>> {
        let defaults = nextrs_server::ImageOptions::default();
        let budgets = image_budgets(
            self.image_memory_budget,
            self.image_source_budget,
            self.image_cache_max_memory,
            container_limit,
            physical,
            &defaults,
        );
        if budgets.clamped {
            tracing::info!(
                container_limit_mib = container_limit.unwrap_or_default() / (1024 * 1024),
                memory_budget_mib = budgets.memory / (1024 * 1024),
                source_budget_mib = budgets.source / (1024 * 1024),
                decode_limit_mib = budgets.decode / (1024 * 1024),
                cache_mib = budgets.cache / (1024 * 1024),
                "image budgets sized from the container's memory limit (set \
                 --image-memory-budget, --image-source-budget and \
                 --image-cache-max-memory to override)"
            );
        }
        let dir = match &self.image_cache_dir {
            Some(dir) => Some(checked_dir(
                dir,
                &[project_dir.to_path_buf()],
                "--image-cache-dir",
            )?),
            None => None,
        };
        let mib = |value: u64| value.max(1).saturating_mul(1024 * 1024);
        Ok(nextrs_server::ImageOptions {
            network,
            concurrency: self
                .image_concurrency
                .unwrap_or(defaults.concurrency)
                .max(1),
            max_queued: self.image_max_queued,
            max_input_pixels: self.image_max_input_pixels.max(1),
            timeout: match self.image_timeout {
                Some(value) => Some(seconds(value).ok_or("--image-timeout must be positive")?),
                None => None,
            },
            memory_budget: budgets.memory,
            source_budget: budgets.source,
            max_decode_bytes: budgets.decode,
            cache: nextrs_server::ImageCacheOptions {
                dir,
                max_memory_bytes: budgets.cache,
                max_disk_bytes: mib(self.image_cache_max_disk),
                ..defaults.cache
            },
            ..defaults
        })
    }
}

/// Resolves `dir` (symlinks in existing ancestors included) and refuses it
/// inside one of `forbidden`; does not create it.
fn checked_dir(
    dir: &std::path::Path,
    forbidden: &[PathBuf],
    flag: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let absolute = std::path::absolute(dir)?;
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    while !existing.exists() {
        missing.push(
            existing
                .file_name()
                .ok_or(format!("{flag} has no parent"))?,
        );
        existing = existing.parent().ok_or(format!("{flag} has no parent"))?;
    }
    let mut resolved = std::fs::canonicalize(existing)?;
    for part in missing.iter().rev() {
        if *part == ".." || *part == "." {
            return Err(format!("{flag} must not contain '.' or '..' components").into());
        }
        resolved.push(part);
    }
    if let Some(root) = forbidden.iter().find(|root| resolved.starts_with(root)) {
        return Err(format!(
            "{flag} {} is inside {}; choose a directory outside the build and node_modules",
            dir.display(),
            root.display()
        )
        .into());
    }
    Ok(resolved)
}

/// Reverse proxies and the X-Forwarded-* headers Next.js trusts.
#[derive(clap::Args)]
#[command(next_help_heading = "Reverse proxy")]
struct ProxyArgs {
    /// Address or CIDR range of a reverse proxy (repeatable). Then only
    /// connections from these addresses keep X-Forwarded-*, Forwarded,
    /// X-Real-IP and the client-address headers CDNs set (True-Client-IP,
    /// CF-Connecting-IP and the like); they are removed from every other
    /// request before Next.js (which uses them for Server Action origin
    /// checks, redirects and absolute URLs) or the application sees it.
    /// The proxy must overwrite these headers, not append to them. Without
    /// any forwarded-header option they are removed from every request.
    #[arg(
        long = "trusted-proxy",
        value_name = "CIDR",
        conflicts_with = "strip_forwarded_headers"
    )]
    trusted_proxy: Vec<String>,
    /// Remove forwarded headers from every request (no proxy in front).
    #[arg(long)]
    strip_forwarded_headers: bool,
    /// Pass forwarded headers through from every client, as next start
    /// does. Only behind a proxy that overwrites all of them on every
    /// request; any client that reaches NextRS directly can then claim
    /// another host or scheme to Next.js.
    #[arg(
        long,
        conflicts_with_all = ["trusted_proxy", "strip_forwarded_headers"]
    )]
    pass_forwarded_headers: bool,
}

impl ProxyArgs {
    fn policy(&self) -> Result<ForwardedHeaders, Box<dyn std::error::Error>> {
        if self.strip_forwarded_headers {
            return Ok(ForwardedHeaders::Strip);
        }
        if self.pass_forwarded_headers {
            return Ok(ForwardedHeaders::Pass);
        }
        if self.trusted_proxy.is_empty() {
            return Ok(ForwardedHeaders::Unconfigured);
        }
        let ranges = self
            .trusted_proxy
            .iter()
            .map(|cidr| {
                cidr.parse::<AddrRange>()
                    .map_err(|e| format!("--trusted-proxy {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ForwardedHeaders::TrustedProxies(ranges))
    }
}

/// The data cache (fetch cache, unstable_cache) shared by all isolates.
#[derive(clap::Args)]
#[command(next_help_heading = "Data cache")]
struct CacheArgs {
    /// Persist the data cache in this directory (created with mode 0700),
    /// so entries survive restarts. Must be outside the build and
    /// node_modules. Without it the cache is in memory only.
    #[arg(long, value_name = "DIR")]
    cache_dir: Option<PathBuf>,
    /// Entry bytes kept in memory.
    #[arg(long, value_name = "MIB", default_value_t = 50)]
    cache_max_memory: u64,
    /// Entry bytes kept on disk (with --cache-dir).
    #[arg(long, value_name = "MIB", default_value_t = 1024)]
    cache_max_disk: u64,
    /// Larger data-cache entries (fetch, unstable_cache) are not cached
    /// (Next's own limit is 2 MB).
    #[arg(long, value_name = "MIB", default_value_t = 2)]
    cache_max_entry: u64,
    /// Larger response-cache entries (ISR pages and route handler output,
    /// all of a page's HTML, RSC and segments) are not cached; such a page
    /// is rendered on every request.
    #[arg(long, value_name = "MIB", default_value_t = 16)]
    cache_max_response: u64,
    /// Leave caching to Next's default handler: separate per isolate,
    /// in memory only.
    #[arg(long, conflicts_with = "cache_dir")]
    no_shared_cache: bool,
}

impl CacheArgs {
    fn config(
        &self,
        read_roots: &[PathBuf],
    ) -> Result<Option<CacheConfig>, Box<dyn std::error::Error>> {
        if self.no_shared_cache {
            return Ok(None);
        }
        let dir = match &self.cache_dir {
            None => None,
            Some(dir) => {
                // Checked before anything is created: the nearest existing
                // ancestor, symlinks resolved, plus the components to create.
                let absolute = std::path::absolute(dir)?;
                let mut existing = absolute.as_path();
                let mut missing = Vec::new();
                while !existing.exists() {
                    missing.push(existing.file_name().ok_or("--cache-dir has no parent")?);
                    existing = existing.parent().ok_or("--cache-dir has no parent")?;
                }
                let mut resolved = std::fs::canonicalize(existing)?;
                for part in missing.iter().rev() {
                    if *part == ".." || *part == "." {
                        return Err("--cache-dir must not contain '.' or '..' components".into());
                    }
                    resolved.push(part);
                }
                if let Some(root) = read_roots.iter().find(|root| resolved.starts_with(root)) {
                    return Err(format!(
                        "--cache-dir {} is inside {}, which JavaScript can read; choose a directory outside the build and node_modules",
                        dir.display(),
                        root.display()
                    )
                    .into());
                }
                create_private_dir(&resolved)?;
                Some(resolved)
            }
        };
        let mib = |value: u64| value.max(1).saturating_mul(1024 * 1024);
        Ok(Some(CacheConfig {
            dir,
            max_memory_bytes: mib(self.cache_max_memory),
            max_disk_bytes: mib(self.cache_max_disk),
            max_entry_bytes: mib(self.cache_max_entry),
            max_response_bytes: mib(self.cache_max_response),
            ..CacheConfig::default()
        }))
    }
}

/// Creates a cache directory (and any missing ancestors) with mode 0700, as
/// `--help` promises. An existing directory keeps its mode: the operator chose
/// it. (`create_dir_all` here used the umask, 0755 by default, and the
/// runtime's own 0700 creation then found the directory already present.)
fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// Outbound `fetch` and TCP sockets. Denied entirely unless `--net-allow`
/// is given.
#[derive(clap::Args)]
#[command(next_help_heading = "Outbound network (fetch, sockets)")]
struct NetArgs {
    /// Destination JavaScript may reach (repeatable). For fetch: `host`,
    /// `host:port`, `scheme://host[:port]` or `*.domain` (without a scheme
    /// only https; without a port only the scheme's default). For TCP
    /// sockets (node:net, node:tls: database and Redis clients):
    /// `tcp://host:port`, port mandatory. A fetch rule never allows a
    /// socket, nor a socket rule a fetch. Hosts must also resolve to public
    /// addresses (see --net-allow-addr).
    #[arg(long = "net-allow", value_name = "ORIGIN")]
    allow: Vec<String>,
    /// Non-public address or CIDR range that allowed hosts may resolve to
    /// (repeatable), e.g. 127.0.0.1 for a local development API. Loopback,
    /// private, link-local (cloud metadata) and other special ranges are
    /// refused otherwise.
    #[arg(long = "net-allow-addr", value_name = "CIDR")]
    allow_addr: Vec<String>,
    /// From sending a request to its response head, redirects included.
    #[arg(long = "net-timeout", value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 30.0)]
    timeout: f64,
    /// Longest wait for the next chunk of a response body.
    #[arg(
        long = "net-body-timeout",
        value_name = "SECONDS",
        value_parser = parse_seconds,
        default_value_t = 30.0
    )]
    body_timeout: f64,
    /// Response body limit per fetch (after decompression).
    #[arg(long = "net-max-response", value_name = "MIB", default_value_t = 32)]
    max_response: u64,
    /// PEM file of certificate authorities to trust beside the built-in
    /// roots (repeatable), as NODE_EXTRA_CA_CERTS does for next start: a
    /// private CA for internal image, API or database hosts. Verification
    /// is never turned off by this option.
    #[arg(long = "net-ca-file", value_name = "PEM")]
    ca_file: Vec<PathBuf>,
    /// Open and connecting TCP sockets per isolate (node:net, node:tls);
    /// the process never holds more than --isolates times this.
    #[arg(long = "net-max-sockets", value_name = "COUNT", default_value_t = 64)]
    max_sockets: usize,
    /// Connect timeout per address tried for TCP sockets (and name lookups).
    #[arg(
        long = "net-connect-timeout",
        value_name = "SECONDS",
        value_parser = parse_seconds,
        default_value_t = 10.0
    )]
    connect_timeout: f64,
    /// Socket destination (repeatable, `tcp://host:port`, covered by a
    /// tcp:// rule in --net-allow) for which application code may pass
    /// `rejectUnauthorized: false` to tls.connect. Off by default: without
    /// this the application cannot turn certificate verification off.
    /// Logged at start and on each such connection; counted in the metrics.
    #[arg(long = "net-tls-insecure", value_name = "DESTINATION")]
    tls_insecure: Vec<String>,
}

impl NetArgs {
    fn config(&self) -> Result<Option<NetworkConfig>, Box<dyn std::error::Error>> {
        if self.max_sockets == 0 {
            return Err("--net-max-sockets must be at least 1".into());
        }
        if self.allow.is_empty() {
            if !self.allow_addr.is_empty() {
                return Err("--net-allow-addr needs at least one --net-allow".into());
            }
            if !self.ca_file.is_empty() {
                return Err("--net-ca-file needs at least one --net-allow".into());
            }
            if !self.tls_insecure.is_empty() {
                return Err("--net-tls-insecure needs the destination in --net-allow".into());
            }
            return Ok(None);
        }
        let allow = self
            .allow
            .iter()
            .map(|rule| {
                rule.parse::<AllowRule>()
                    .map_err(|e| format!("--net-allow {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let allow_addrs = self
            .allow_addr
            .iter()
            .map(|range| {
                range
                    .parse::<AddrRange>()
                    .map_err(|e| format!("--net-allow-addr {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let defaults = NetworkLimits::default();
        let positive = |value: f64, name: &str| {
            seconds(value).ok_or_else(|| format!("{name} must be positive"))
        };
        if !self.tls_insecure.is_empty() && !allow.iter().any(|rule| rule.scheme() == Scheme::Tcp) {
            return Err("--net-tls-insecure needs a tcp:// destination in --net-allow".into());
        }
        let mut config = NetworkConfig {
            policy: NetworkPolicy { allow, allow_addrs },
            limits: NetworkLimits {
                headers_timeout: positive(self.timeout, "--net-timeout")?,
                body_idle_timeout: positive(self.body_timeout, "--net-body-timeout")?,
                max_response_bytes: self.max_response.max(1).saturating_mul(1024 * 1024),
                ..defaults
            },
            sockets: SocketLimits {
                max_per_isolate: self.max_sockets,
                connect_timeout: positive(self.connect_timeout, "--net-connect-timeout")?,
                dns_timeout: positive(self.connect_timeout, "--net-connect-timeout")?,
                ..SocketLimits::default()
            },
            ..NetworkConfig::default()
        };
        for destination in &self.tls_insecure {
            let rule = destination
                .parse::<AllowRule>()
                .map_err(|e| format!("--net-tls-insecure {e}"))?;
            config
                .add_tls_insecure(rule)
                .map_err(|e| format!("--net-tls-insecure {e}"))?;
        }
        for path in &self.ca_file {
            let pem = std::fs::read(path)
                .map_err(|e| format!("--net-ca-file {}: {e}", path.display()))?;
            config
                .add_ca_pem(&pem)
                .map_err(|e| format!("--net-ca-file {}: {e}", path.display()))?;
        }
        Ok(Some(config))
    }
}

/// Runtime limits. Durations are in seconds; 0 disables a timeout.
#[derive(clap::Args)]
#[command(next_help_heading = "Runtime limits")]
struct LimitArgs {
    /// V8 isolates for dynamic routes, each with its own thread, heap and
    /// event loop.
    #[arg(long, default_value_t = 1)]
    isolates: usize,
    /// Requests executing concurrently in one isolate.
    #[arg(long, default_value_t = 128)]
    max_concurrent: usize,
    /// Requests that may wait for an isolate; beyond this they get 503.
    #[arg(long, default_value_t = 512)]
    max_queued: usize,
    /// Longest wait for an isolate before a 503.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 10.0)]
    queue_timeout: f64,
    /// Deadline per dynamic request, including waitUntil/after() work.
    /// Expiry gives a 504 (or aborts a started response).
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 60.0)]
    request_timeout: f64,
    /// Terminate and replace an isolate whose JavaScript runs this long on
    /// the CPU without yielding (thread CPU time; a turn blocked off the CPU,
    /// as on a slow disk or under CPU throttling, is ended only after 6
    /// times this in wall time). Affects every request in that isolate.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 10.0)]
    js_stall_timeout: f64,
    /// Longest an isolate may take to start (loading Next's bundles); 0
    /// disables it. Expiry fails startup, or restarts the isolate with
    /// backoff after a failure.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 60.0)]
    js_bootstrap_timeout: f64,
    /// V8 heap limit per isolate; reaching it replaces the isolate. A
    /// number of MiB, or `auto`: budget the container's memory limit (or
    /// the machine's memory) over all --isolates after reserving NextRS's
    /// native memory, and size the rest of each heap as V8 would for that
    /// share. Default: `auto` under a container memory limit, else V8's
    /// own limit from the machine's memory (`auto` with --profile balanced
    /// or low-memory; V8's own with --profile performance). Bounds the
    /// JavaScript heap only, not the process.
    #[arg(long, value_name = "MIB|auto")]
    js_heap_limit: Option<HeapLimit>,
    /// Response bytes buffered per request before backpressure applies.
    #[arg(long, value_name = "KIB", default_value_t = 64)]
    response_buffer: usize,
    /// Request bodies above this get a 413 (chunked ones included).
    #[arg(long, value_name = "MIB", default_value_t = 10)]
    max_request_body: u64,
    /// Memory for gzip copies of immutable responses (/_next/static files
    /// and prerendered pages), each compressed once instead of per
    /// request; least recently used copies are dropped beyond it. 0 turns
    /// the cache off.
    /// [default: 32; 8 with --profile low-memory]
    #[arg(long, value_name = "MIB")]
    compression_cache: Option<usize>,
    /// Experimental: serve prerendered pages (HTML, RSC payloads,
    /// segment prefetches, static Pages Router pages) from their build
    /// files through a cache of at most this much memory, least recently
    /// used bodies dropped beyond it, instead of reading all of them into
    /// memory at startup. Startup and idle memory then stop growing with
    /// the size of the prerendered output. A file changed since startup is
    /// refused (500), never served: deploy a new build to a new directory,
    /// not over the running one. With --native-buffer-budget, the cached
    /// and in-flight bodies are part of that budget: bodies above a quarter
    /// of it (or 4 MiB) are streamed from their files in budgeted chunks
    /// and never held whole, and cached bodies are dropped when the budget
    /// needs their room. 0 keeps none in memory. Without the flag every prerendered page is read at startup,
    /// as before.
    #[arg(long, value_name = "MIB")]
    prerender_cache: Option<u64>,
    /// Open connections; more wait in the accept backlog.
    #[arg(long, default_value_t = 1024)]
    max_connections: usize,
    /// Close connections whose client stops reading for this long.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 30.0)]
    write_timeout: f64,
    /// While a request body is being read, fail it (and close the
    /// connection) when the client sends nothing for this long. 0 turns it
    /// off.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 30.0)]
    request_body_idle_timeout: f64,
    /// On SIGINT/SIGTERM, how long in-flight requests may finish.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds, default_value_t = 10.0)]
    shutdown_grace: f64,
    /// Experimental: V8 flags, space-separated, values as --flag=value
    /// (e.g. "--max-semi-space-size=8"). Apply to every isolate. Heap and
    /// garbage-collector sizing and tracing flags are accepted; any other
    /// flag needs --allow-unsafe-v8-flags; flags that expose engine
    /// internals, remove WebAssembly bounds checks or fix the hash seed
    /// are refused. For tuning experiments only.
    #[arg(long, value_name = "FLAGS", allow_hyphen_values = true)]
    v8_flags: Option<String>,
    /// Accept --v8-flags outside the heap and garbage-collector tuning set
    /// (profiling, compiler and diagnostic flags). They change how V8
    /// compiles or checks code, can write files, and some end the process:
    /// for diagnosis, not production.
    #[arg(long, requires = "v8_flags")]
    allow_unsafe_v8_flags: bool,
    /// Serve metrics and health on this address: /metrics (Prometheus),
    /// /metrics.json, /healthz (liveness) and /readyz (readiness). No
    /// authentication: keep it on loopback or a private network. At most 16
    /// connections, with 10 s header and write deadlines.
    #[arg(long, value_name = "ADDR")]
    metrics_addr: Option<SocketAddr>,
    /// /readyz reports ready only with at least this many isolates ready
    /// (and never once shutdown has begun).
    #[arg(long, value_name = "N", default_value_t = 1)]
    ready_min_isolates: usize,
    /// Preset values for the memory settings below and for
    /// --js-heap-limit and --compression-cache; flags given explicitly
    /// win. Without a profile, `performance`'s settings apply, except that
    /// the heaps are sized from a container's memory limit when there is
    /// one. See docs/configuration.md#memory for what each profile sets.
    #[arg(long, value_enum, value_name = "PROFILE")]
    profile: Option<Profile>,
    /// After this long without requests, every isolate collects garbage
    /// and the native allocator returns its free memory to the system,
    /// once per idle period. Up to about one request per 3 s (health
    /// checks) still counts as idle. 0 disables it; at most 86400. [default: 0;
    /// 30 with --profile balanced, 10 with low-memory]
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds)]
    memory_reclaim_idle: Option<f64>,
    /// The same, also under load (at most every 10 s), while the
    /// container's working set is at least this percentage of its memory
    /// limit; no effect without a limit. Not a memory limit: the kernel
    /// still enforces the container's. 0 disables it. [default: 0; 90
    /// with --profile balanced, 85 with low-memory]
    #[arg(long, value_name = "PERCENT")]
    memory_pressure_reclaim: Option<f64>,
    /// Native allocator (glibc) arenas. Fewer can mean less retained
    /// memory with many allocating threads, or more (on one measured
    /// application, 2 arenas retained more than the default); measure
    /// before using it. 0 keeps
    /// glibc's default (8 per CPU of the machine). MALLOC_ARENA_MAX in the
    /// environment takes precedence. [default: 0]
    #[arg(long, value_name = "N")]
    malloc_arena_max: Option<usize>,
}

/// How long memory admission counts a request's estimate
/// (--memory-admission-accounting).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum AdmissionAccounting {
    Sampled,
    Committed,
}

#[derive(clap::Args)]
#[command(next_help_heading = "Resource controls (experimental, opt-in)")]
struct ResourceArgs {
    /// Memory-aware admission: while the container's working set is near
    /// its memory budget, JavaScript requests wait (elevated) or get a 503
    /// with Retry-After (critical); one request is always admitted when
    /// none runs. Static files, prerendered pages and health checks are
    /// not affected (unless the build's proxy/middleware runs for them).
    /// Best effort, on measured memory and per-request estimates: not a
    /// memory limit.
    #[arg(long)]
    memory_admission: bool,
    /// Budget admission compares against [default: the container's memory
    /// limit]. Required without a memory cgroup. Set it below the limit
    /// when other processes share the container's cgroup.
    #[arg(long, value_name = "MIB", requires = "memory_admission")]
    memory_admission_budget: Option<u64>,
    /// Working set, as a percentage of the budget, from which concurrency
    /// is capped (--memory-admission-max-active) and the rest wait.
    #[arg(
        long,
        value_name = "PERCENT",
        default_value_t = 85.0,
        requires = "memory_admission"
    )]
    memory_admission_pressure: f64,
    /// Working set from which new requests are refused (503).
    #[arg(
        long,
        value_name = "PERCENT",
        default_value_t = 95.0,
        requires = "memory_admission"
    )]
    memory_admission_critical: f64,
    /// Memory each admitted request is assumed to need (uploads add their
    /// declared length). An estimate; how long it counts is
    /// --memory-admission-accounting.
    #[arg(
        long,
        value_name = "MIB",
        default_value_t = 2,
        requires = "memory_admission"
    )]
    memory_admission_reserve: u64,
    /// JavaScript requests allowed at once, over all isolates, under
    /// memory pressure [default: 4 per isolate].
    #[arg(long, value_name = "N", requires = "memory_admission")]
    memory_admission_max_active: Option<usize>,
    /// How long an admitted request's estimate counts: `sampled`, until the
    /// next memory reading (50 ms); `committed`, until the request ends,
    /// less the working-set growth measured since, at most
    /// --memory-admission-commitment-ttl. `committed` also counts requests
    /// that allocate after waiting (on a backend, a body), and holds more
    /// requests back while estimates are outstanding.
    #[arg(
        long,
        value_name = "POLICY",
        value_enum,
        default_value_t = AdmissionAccounting::Sampled,
        requires = "memory_admission"
    )]
    memory_admission_accounting: AdmissionAccounting,
    /// With committed accounting, the longest one request's estimate
    /// counts (long-lived streams must not hold the headroom).
    #[arg(
        long,
        value_name = "SECONDS",
        value_parser = parse_seconds,
        default_value_t = 2.0,
        requires = "memory_admission"
    )]
    memory_admission_commitment_ttl: f64,
    /// Working set from which new JavaScript requests are refused even
    /// when none runs, except one per
    /// --memory-admission-emergency-interval [default: no such state;
    /// critical admits one whenever none runs]. At least the critical
    /// threshold.
    #[arg(long, value_name = "PERCENT", requires = "memory_admission")]
    memory_admission_emergency: Option<f64>,
    /// In the emergency state, least time between two requests admitted
    /// while none runs; 0: none until memory falls (an application whose
    /// resident memory alone is above the threshold then serves no
    /// JavaScript).
    #[arg(
        long,
        value_name = "SECONDS",
        value_parser = parse_seconds,
        default_value_t = 5.0,
        requires = "memory_admission_emergency"
    )]
    memory_admission_emergency_interval: f64,
    /// Limit on ArrayBuffer memory (new ArrayBuffer, typed arrays, Buffer)
    /// over all isolates. An allocation of 64 KiB or more past it fails
    /// with a RangeError in the request that made it, after V8 has
    /// collected garbage; the isolate keeps serving. Buffers made in Rust
    /// (request bodies, fetch chunks) are not counted, but the copies
    /// JavaScript receives of them are (fs.readFileSync, one-shot zlib,
    /// Response and Blob arrayBuffer()). TextEncoder.encode,
    /// Buffer.from(string) and resizable ArrayBuffers are not counted.
    #[arg(long, value_name = "MIB")]
    js_external_memory_limit: Option<usize>,
    /// Byte budget for native buffers, over all requests: static and
    /// public/ file bytes read for a response, and request bodies buffered
    /// for the proxy (middleware), and with --prerender-cache the
    /// prerendered bodies it reads or keeps. Requests wait for room up to
    /// --native-buffer-wait, then get a 503 with Retry-After. Files and
    /// prerendered bodies above a quarter of the budget (or 4 MiB) are
    /// streamed in chunks; a proxy request body that cannot fit in the
    /// budget gets a 413.
    #[arg(long, value_name = "MIB")]
    native_buffer_budget: Option<u64>,
    /// Experimental: a floor for each isolate's semi-space (MiB, rounded
    /// down to a power of two). The young generation (3 × this) takes its
    /// room from the old generation, so --js-heap-limit is unchanged; at
    /// most half the heap. Needs --js-heap-limit (or a profile that sets
    /// it). For CPU measurements; not validated as a default.
    #[arg(long, value_name = "MIB")]
    js_young_semi_space: Option<usize>,
    /// Longest wait for room in --native-buffer-budget.
    #[arg(
        long,
        value_name = "SECONDS",
        value_parser = parse_seconds,
        default_value_t = 2.0,
        requires = "native_buffer_budget"
    )]
    native_buffer_wait: f64,
}

impl ResourceArgs {
    /// Checks the server-side settings (also without an executor).
    fn validate(&self) -> Result<(), String> {
        if self.native_buffer_budget == Some(0) {
            return Err(
                "--native-buffer-budget: at least 1 MiB (omit the flag to turn it off)".into(),
            );
        }
        if !self.native_buffer_wait.is_finite() || !(0.0..=60.0).contains(&self.native_buffer_wait)
        {
            return Err("--native-buffer-wait: seconds, 0 to 60".into());
        }
        Ok(())
    }

    fn native_buffer_budget(&self) -> Option<Arc<nextrs_server::NativeBufferBudget>> {
        let mib = self.native_buffer_budget.filter(|m| *m > 0)?;
        // Checked in `apply`: finite, 0 to 60.
        let wait = Duration::from_secs_f64(self.native_buffer_wait.clamp(0.0, 60.0));
        tracing::info!(
            budget_mib = mib,
            wait_ms = wait.as_millis() as u64,
            "native buffer budget enabled (static files, proxy request bodies, file-backed prerenders)"
        );
        Some(nextrs_server::NativeBufferBudget::new(
            mib.saturating_mul(1024 * 1024),
            wait,
        ))
    }

    fn apply(&self, limits: &mut Limits) -> Result<(), String> {
        const MIB: u64 = 1024 * 1024;
        if self.memory_admission {
            if self.memory_admission_budget == Some(0) {
                return Err("--memory-admission-budget: at least 1 MiB".into());
            }
            let seconds = |value: f64, flag: &str| {
                if value.is_finite() && (0.0..=3600.0).contains(&value) {
                    Ok(Duration::from_secs_f64(value))
                } else {
                    Err(format!("{flag}: seconds, 0 to 3600"))
                }
            };
            let interval = seconds(
                self.memory_admission_emergency_interval,
                "--memory-admission-emergency-interval",
            )?;
            let admission = nextrs_runtime::MemoryAdmission {
                budget_bytes: self.memory_admission_budget.map(|m| m.saturating_mul(MIB)),
                pressure_percent: self.memory_admission_pressure,
                critical_percent: self.memory_admission_critical,
                request_reserve_bytes: self.memory_admission_reserve.saturating_mul(MIB),
                pressure_max_active: self.memory_admission_max_active.map(|n| n.max(1)),
                accounting: match self.memory_admission_accounting {
                    AdmissionAccounting::Sampled => nextrs_runtime::AdmissionAccounting::Sampled,
                    AdmissionAccounting::Committed => {
                        nextrs_runtime::AdmissionAccounting::Committed
                    }
                },
                commitment_ttl: seconds(
                    self.memory_admission_commitment_ttl,
                    "--memory-admission-commitment-ttl",
                )?,
                emergency_percent: self.memory_admission_emergency,
                emergency_progress_interval: (!interval.is_zero()).then_some(interval),
                ..nextrs_runtime::MemoryAdmission::default()
            };
            admission
                .validate()
                .map_err(|e| format!("--memory-admission: {e}"))?;
            limits.memory_admission = Some(admission);
        }
        if let Some(mib) = self.js_external_memory_limit {
            if mib == 0 {
                return Err("--js-external-memory-limit: at least 1 MiB".into());
            }
            limits.external_memory_limit_bytes = Some(mib.saturating_mul(1024 * 1024));
        }
        self.validate()?;
        if let Some(mib) = self.js_young_semi_space {
            if !(1..=64).contains(&mib) {
                return Err("--js-young-semi-space: 1 to 64 MiB".into());
            }
            if limits.heap_limit_bytes.is_none() && limits.heap_memory_bytes.is_none() {
                tracing::warn!(
                    "--js-young-semi-space has no effect without --js-heap-limit (or a profile \
                     that sets it): V8 sizes the heap itself"
                );
            } else {
                limits.young_semi_space_floor_bytes = Some(mib * 1024 * 1024);
            }
        }
        Ok(())
    }
}

/// `--js-heap-limit`: MiB, or `auto` (from the container's memory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeapLimit {
    Auto,
    Mib(usize),
    /// The default without a profile: `auto` under a container memory
    /// limit (below the machine's memory), V8's own sizing otherwise.
    Container,
}

impl std::str::FromStr for HeapLimit {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        match s.parse::<usize>() {
            Ok(mib) if mib > 0 && mib <= 1 << 20 => Ok(Self::Mib(mib)),
            _ => Err(format!("{s}: a number of MiB (1 to 1048576) or `auto`")),
        }
    }
}

/// `--profile`: documented presets for the memory settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Profile {
    /// V8's own heap sizing (from the machine's memory, also inside a
    /// container), no reclamation, glibc's arenas, a 32 MiB compression
    /// cache. Without a profile the same, except that the heaps are sized
    /// from a container's memory limit when there is one.
    Performance,
    /// Heap sized from the container's memory, idle (30 s) and pressure
    /// (90 %) reclamation.
    Balanced,
    /// As balanced with earlier reclamation (10 s, 85 %) and an 8 MiB
    /// compression cache.
    LowMemory,
}

/// The memory settings in effect: the profile's values, then explicit flags.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MemorySettings {
    heap_limit: Option<HeapLimit>,
    compression_cache_mib: usize,
    reclaim_idle: Option<Duration>,
    pressure_percent: Option<f64>,
    malloc_arena_max: usize,
}

impl MemorySettings {
    fn profile(profile: Profile) -> Self {
        match profile {
            Profile::Performance => Self {
                heap_limit: None,
                compression_cache_mib: 32,
                reclaim_idle: None,
                pressure_percent: None,
                malloc_arena_max: 0,
            },
            Profile::Balanced => Self {
                heap_limit: Some(HeapLimit::Auto),
                compression_cache_mib: 32,
                reclaim_idle: Some(Duration::from_secs(30)),
                pressure_percent: Some(90.0),
                malloc_arena_max: 0,
            },
            // No arena cap: two arenas retained more memory than glibc's
            // default in the RE-2 screening (RE-2-ALLOCATOR-COMPARISON).
            Profile::LowMemory => Self {
                heap_limit: Some(HeapLimit::Auto),
                compression_cache_mib: 8,
                reclaim_idle: Some(Duration::from_secs(10)),
                pressure_percent: Some(85.0),
                malloc_arena_max: 0,
            },
        }
    }
}

impl MemorySettings {
    /// When the memory reclaimer runs (`--memory-reclaim-idle`,
    /// `--memory-pressure-reclaim`, or the profile's values).
    fn reclaim_policy(&self) -> ReclaimPolicy {
        ReclaimPolicy {
            idle_after: self.reclaim_idle,
            pressure_percent: self.pressure_percent,
            ..ReclaimPolicy::default()
        }
    }
}

/// Trims the native allocator after an isolate replacement only when memory
/// reclamation is enabled (idle or pressure, by flag or profile): the same
/// opt-in as the reclaimer's own trims. Off under the default profile.
fn apply_reclamation(limits: &mut Limits, memory: &MemorySettings) {
    limits.trim_after_replacement = memory.reclaim_policy().is_enabled();
}

/// Applies `--js-heap-limit` (or the profile's) to the executor's limits.
/// `auto` budgets the container's memory over the whole isolate pool
/// ([`nextrs_runtime::heap_budget`]), after reserving `native_caches` bytes
/// of bounded native caches; a number is a per-isolate limit, as given (the
/// operator's override). Logs what was decided and warns when the heaps
/// cannot fit. Refuses `auto` when the memory cannot hold even the minimum
/// heaps beside the process's fixed reserve: that configuration ends in a
/// container OOM kill, not in an isolate replacement.
fn apply_heap_limit(
    limits: &mut Limits,
    memory: &MemorySettings,
    native_caches: u64,
) -> Result<Option<HeapWarning>, String> {
    let cgroup = nextrs_runtime::Cgroup::locate();
    let probe = MemoryProbe {
        cgroup_memory: cgroup.as_ref().and_then(nextrs_runtime::Cgroup::read),
        cgroup_dir: cgroup.map(|c| c.dir),
        physical: nextrs_runtime::physical_memory(),
    };
    apply_heap_limit_with(limits, memory, native_caches, &probe)
}

/// What [`apply_heap_limit`] read about the machine and its container.
struct MemoryProbe {
    cgroup_memory: Option<nextrs_runtime::CgroupMemory>,
    cgroup_dir: Option<PathBuf>,
    physical: Option<u64>,
}

/// The warning [`apply_heap_limit`] logged, for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeapWarning {
    /// An explicit `--js-heap-limit` whose pool, with the reserve, exceeds
    /// the available memory.
    ExplicitExceeds,
    /// `auto` gave every isolate the minimum heap.
    Clamped,
    /// `auto` without any memory figure: V8's sizing applies.
    NoMemoryFigure,
}

fn apply_heap_limit_with(
    limits: &mut Limits,
    memory: &MemorySettings,
    native_caches: u64,
    probe: &MemoryProbe,
) -> Result<Option<HeapWarning>, String> {
    const MIB: u64 = 1024 * 1024;
    let isolates = limits.isolates.max(1);
    let cgroup_memory = probe.cgroup_memory;
    let container_limit = cgroup_memory.and_then(|m| m.limit);
    let physical = probe.physical;
    let available = match (container_limit, physical) {
        (Some(l), Some(p)) => Some(l.min(p)),
        (l, p) => l.or(p),
    };
    let budget = available.map(|a| nextrs_runtime::heap_budget(a, isolates, native_caches));
    // The default without a profile: `auto` under a container limit below
    // the machine's memory, V8's own sizing otherwise (RES-07).
    let implicit = memory.heap_limit == Some(HeapLimit::Container);
    let heap_limit = match memory.heap_limit {
        Some(HeapLimit::Container) => container_limit
            .filter(|l| physical.is_none_or(|p| *l < p))
            .map(|_| HeapLimit::Auto),
        other => other,
    };
    match heap_limit {
        Some(HeapLimit::Mib(mib)) => {
            limits.heap_limit_bytes = Some(mib.saturating_mul(1024 * 1024));
            let heap = u64::try_from(mib).unwrap_or(u64::MAX).saturating_mul(MIB);
            // The operator's number is applied as given; the warning names
            // the reserve the pool needs beside it.
            if let Some(budget) = budget
                && budget.pool_bytes(heap) > budget.available
            {
                tracing::warn!(
                    heap_limit_mib = mib,
                    isolates,
                    available_mib = budget.available / MIB,
                    reserved_mib = budget.reserved / MIB,
                    auto_heap_limit_mib = budget.heap_limit / MIB,
                    source = if container_limit.is_some() {
                        "cgroup limit"
                    } else {
                        "physical memory"
                    },
                    "--js-heap-limit: the isolates' heaps together, with NextRS's native reserve, \
                     may grow past the memory available; the kernel enforces a container's \
                     limit by killing the process. Consider --js-heap-limit auto or fewer \
                     --isolates"
                );
                return Ok(Some(HeapWarning::ExplicitExceeds));
            }
        }
        Some(HeapLimit::Auto) => {
            let Some(budget) = budget else {
                tracing::warn!(
                    "--js-heap-limit auto: neither a container limit nor the machine's memory \
                     could be read; V8's default heap sizing applies"
                );
                return Ok(Some(HeapWarning::NoMemoryFigure));
            };
            if budget.insufficient() {
                return Err(format!(
                    "--js-heap-limit auto: {available} MiB of memory ({source}) cannot hold \
                     {isolates} isolate(s): their minimum heaps ({min} MiB each) and NextRS's \
                     fixed native reserve ({fixed} MiB, caches included) need at least \
                     {minimum} MiB, so heap growth would end in an out-of-memory kill of the \
                     whole process. Use fewer --isolates, a smaller --compression-cache, \
                     --prerender-cache or --native-buffer-budget, more memory, or set \
                     --js-heap-limit <MiB> to choose the heap size yourself{implicit}",
                    implicit = if implicit {
                        " (the heaps are sized from the container by default; --profile \
                         performance keeps V8's own sizing)"
                    } else {
                        ""
                    },
                    available = budget.available / MIB,
                    source = if container_limit.is_some_and(|l| physical.is_none_or(|p| l <= p)) {
                        "the container's limit"
                    } else {
                        "the machine's memory"
                    },
                    min = nextrs_runtime::HEAP_BUDGET_MIN / MIB,
                    fixed = budget.minimum.saturating_sub(
                        nextrs_runtime::HEAP_BUDGET_MIN
                            .saturating_mul(u64::try_from(isolates).unwrap_or(u64::MAX))
                    ) / MIB,
                    minimum = budget.minimum.div_ceil(MIB),
                ));
            }
            limits.heap_memory_bytes = Some(budget.sizing_memory);
            limits.heap_limit_bytes =
                Some(usize::try_from(budget.heap_limit).unwrap_or(usize::MAX));
            tracing::info!(
                available_mib = budget.available / MIB,
                source = match (container_limit, cgroup_memory.and_then(|m| m.limit_kind)) {
                    (Some(_), Some(nextrs_runtime::LimitKind::High)) => "cgroup memory.high",
                    (Some(l), _) if physical.is_none_or(|p| l <= p) => "cgroup limit",
                    _ => "physical memory",
                },
                cgroup = %probe.cgroup_dir.as_ref().map_or_else(|| "none".into(), |d| d.display().to_string()),
                isolates,
                reserved_mib = budget.reserved / MIB,
                heap_limit_mib = budget.heap_limit / MIB,
                sizing_memory_mib = budget.sizing_memory / MIB,
                default = implicit,
                "V8 heaps budgeted from the available memory (--js-heap-limit auto)"
            );
            if budget.clamped {
                tracing::warn!(
                    available_mib = budget.available / MIB,
                    isolates,
                    reserved_mib = budget.reserved / MIB,
                    heap_limit_mib = budget.heap_limit / MIB,
                    pool_mib = budget.pool_bytes(budget.heap_limit) / MIB,
                    "--js-heap-limit auto: the memory left after NextRS's native reserve is too \
                     small for this many isolates; each gets the minimum heap and the process \
                     may not fit the container under load (use fewer --isolates or more memory)"
                );
                return Ok(Some(HeapWarning::Clamped));
            }
        }
        Some(HeapLimit::Container) => unreachable!("resolved above"),
        // V8 sizes each heap itself; checked once the isolates have started
        // ([`default_heap_exceeds`]), against the limit V8 applied.
        None => {}
    }
    Ok(None)
}

/// Without a heap limit, V8 sizes each heap from the machine's memory, not
/// from a container's limit: whether `isolates` heaps at the limit V8
/// applied (`v8_heap`), with NextRS's native reserve, can grow past a
/// container limit below the machine's memory. Heap growth there ends in
/// an OOM kill of the whole process, not an isolate replacement (RES-07).
fn default_heap_exceeds(
    container_limit: Option<u64>,
    physical: Option<u64>,
    isolates: usize,
    native_caches: u64,
    v8_heap: u64,
) -> bool {
    match (container_limit, physical) {
        (Some(limit), Some(physical)) if limit < physical => {
            nextrs_runtime::heap_budget(limit, isolates, native_caches).pool_bytes(v8_heap) > limit
        }
        _ => false,
    }
}

/// Logs [`default_heap_exceeds`] once the isolates have started (their
/// heap limits are then known).
fn warn_default_heap(executor: &Executor, memory: &MemorySettings, native_caches: u64) {
    const MIB: u64 = 1024 * 1024;
    if memory.heap_limit.is_some() {
        return;
    }
    let isolates = executor.limits().isolates;
    let v8_heap = executor
        .metrics()
        .executors
        .iter()
        .map(|e| e.heap_limit_bytes as u64)
        .max()
        .unwrap_or(0);
    let container_limit = nextrs_runtime::CgroupMemory::current().and_then(|m| m.limit);
    if v8_heap > 0
        && default_heap_exceeds(
            container_limit,
            nextrs_runtime::physical_memory(),
            isolates,
            native_caches,
            v8_heap,
        )
    {
        tracing::warn!(
            container_limit_mib = container_limit.unwrap_or_default() / MIB,
            isolates,
            v8_heap_limit_mib = v8_heap / MIB,
            "V8 sizes each isolate's heap from the machine's memory, not from the container's \
             limit: heap growth can end in an out-of-memory kill of the whole process instead \
             of an isolate replacement. Use --js-heap-limit auto (or --profile balanced or \
             low-memory) to size the heaps from the container"
        );
    }
}

/// Bytes of the bounded native caches and buffers the operator configured,
/// reserved before the V8 heaps are budgeted: the compression cache, and
/// the larger of the prerender cache and the native buffer budget (with
/// both, the prerender cache's bodies are part of the budget).
fn native_cache_bytes(
    memory: &MemorySettings,
    prerender_mib: Option<u64>,
    buffers_mib: Option<u64>,
) -> u64 {
    const MIB: u64 = 1024 * 1024;
    let compression = u64::try_from(memory.compression_cache_mib).unwrap_or(u64::MAX);
    compression
        .saturating_add(prerender_mib.unwrap_or(0).max(buffers_mib.unwrap_or(0)))
        .saturating_mul(MIB)
}

/// The longest duration a `SECONDS` option accepts: one year. Beyond the
/// range of `Duration` (`1e30`, `inf`) conversion used to panic at start.
const MAX_SECONDS: f64 = 31_536_000.0;

/// Parses a `SECONDS` option: a finite number from 0 to [`MAX_SECONDS`].
/// Refused rather than read as 0, because 0 turns a timeout off: a negative
/// or NaN value used to disable the deadline it was meant to set.
fn parse_seconds(value: &str) -> Result<f64, String> {
    let seconds: f64 = value
        .trim()
        .parse()
        .map_err(|_| format!("'{value}' is not a number of seconds"))?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!(
            "'{value}': expected a finite number of seconds, 0 or more"
        ));
    }
    // Below a millisecond a deadline is effectively zero: every request
    // would time out at once.
    if seconds > 0.0 && seconds < 0.001 {
        return Err(format!(
            "'{value}': at least 0.001 seconds (or 0 to turn a timeout off)"
        ));
    }
    if seconds > MAX_SECONDS {
        return Err(format!(
            "'{value}': at most {MAX_SECONDS} seconds (one year); 0 turns a timeout off"
        ));
    }
    Ok(seconds)
}

/// A positive `SECONDS` value as a duration; `None` for 0. Values reach it
/// only through [`parse_seconds`] (finite, 0 to one year).
fn seconds(value: f64) -> Option<Duration> {
    (value > 0.0).then(|| Duration::from_secs_f64(value.min(MAX_SECONDS)))
}

impl LimitArgs {
    fn memory(&self) -> Result<MemorySettings, String> {
        let mut m = MemorySettings::profile(self.profile.unwrap_or(Profile::Performance));
        if self.profile.is_none() {
            m.heap_limit = Some(HeapLimit::Container);
        }
        if let Some(limit) = self.js_heap_limit {
            m.heap_limit = Some(limit);
        }
        if let Some(mib) = self.compression_cache {
            m.compression_cache_mib = mib;
        }
        if let Some(secs) = self.memory_reclaim_idle {
            if !secs.is_finite() || !(0.0..=86_400.0).contains(&secs) {
                return Err(format!("--memory-reclaim-idle {secs}: seconds, 0 to 86400"));
            }
            m.reclaim_idle = seconds(secs);
        }
        if let Some(percent) = self.memory_pressure_reclaim {
            if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
                return Err(format!(
                    "--memory-pressure-reclaim {percent}: a percentage, 0 to 100"
                ));
            }
            m.pressure_percent = (percent > 0.0).then_some(percent);
        }
        if let Some(arenas) = self.malloc_arena_max {
            m.malloc_arena_max = arenas;
        }
        Ok(m)
    }

    fn executor_limits(&self) -> Limits {
        Limits {
            isolates: self.isolates.max(1),
            max_active_per_isolate: self.max_concurrent.max(1),
            max_queued: self.max_queued,
            queue_timeout: seconds(self.queue_timeout).unwrap_or(Duration::ZERO),
            request_timeout: seconds(self.request_timeout),
            stall_timeout: seconds(self.js_stall_timeout),
            bootstrap_timeout: seconds(self.js_bootstrap_timeout),
            // `--js-heap-limit` (or the profile) is applied by the caller.
            response_buffer_bytes: self.response_buffer.max(1).saturating_mul(1024),
            shutdown_grace: seconds(self.shutdown_grace).unwrap_or(Duration::ZERO),
            ..Limits::default()
        }
    }

    fn serve_options(&self, metrics: Arc<HttpMetrics>) -> ServeOptions {
        ServeOptions {
            max_connections: self.max_connections.max(1),
            write_timeout: seconds(self.write_timeout),
            body_idle_timeout: seconds(self.request_body_idle_timeout),
            shutdown_grace: seconds(self.shutdown_grace).unwrap_or(Duration::ZERO),
            metrics,
            ..ServeOptions::default()
        }
    }
}

/// Resolves on SIGINT or SIGTERM.
async fn shutdown_signal() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = interrupt => {}
        () = terminate => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum JsRuntime {
    /// Never execute JavaScript: dynamic routes answer 501.
    None,
    /// Experimental: Next.js route handlers in an embedded V8 isolate.
    EmbeddedV8,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let format =
        cli.log_format
            .unwrap_or_else(|| match std::env::var("NEXTRS_LOG_FORMAT").as_deref() {
                Ok("json") => LogFormat::Json,
                _ => LogFormat::Text,
            });
    // Doctor reports through its findings; startup logs would repeat them.
    let default_filter = match cli.command {
        Command::Doctor(_) => "off",
        _ => "nextrs=info",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into());
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match format {
        LogFormat::Text => builder.init(),
        LogFormat::Json => builder
            .json()
            .flatten_event(true)
            .with_current_span(false)
            .init(),
    }

    if let Command::Doctor(args) = cli.command {
        return doctor::run(args);
    }
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::Doctor(_) => unreachable!("dispatched in main"),
        Command::Inspect {
            path,
            json,
            ignore_adapter_output,
        } => {
            let info = nextrs_adapter::inspect_with(
                &path,
                &InspectOptions {
                    ignore_adapter_output,
                },
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                print!("{}", render_report(&info));
            }
            Ok(())
        }
        Command::Start {
            path,
            host,
            port,
            allow_unsupported,
            skip_middleware,
            ignore_skip_proxy_url_normalize,
            ignore_adapter_output,
            js_runtime,
            js_env,
            load_env,
            allow_traced_files,
            limits,
            resources,
            net,
            cache,
            proxy,
            images,
        } => {
            if load_env && js_runtime == JsRuntime::None {
                tracing::warn!(
                    "--load-env has no effect without --js-runtime embedded-v8 (no JavaScript runs)"
                );
            }
            if allow_traced_files && js_runtime == JsRuntime::None {
                tracing::warn!(
                    "--allow-traced-files has no effect without --js-runtime embedded-v8 (no JavaScript runs)"
                );
            }
            let memory = limits.memory()?;
            resources.validate()?;
            // Before any thread allocates (glibc's arenas are per thread).
            if memory.malloc_arena_max > 0 {
                let applied = nextrs_runtime::set_malloc_arena_max(memory.malloc_arena_max);
                tracing::debug!(
                    applied,
                    arenas = memory.malloc_arena_max,
                    "malloc arena max"
                );
            }
            if images.malloc_mmap_threshold > 0 {
                let applied = nextrs_runtime::set_malloc_mmap_threshold(
                    images.malloc_mmap_threshold.saturating_mul(1024),
                );
                tracing::debug!(
                    applied,
                    kib = images.malloc_mmap_threshold,
                    "malloc mmap threshold"
                );
            }
            let forwarded = proxy.policy()?;
            match &forwarded {
                // --pass-forwarded-headers on an address other hosts reach:
                // any client can claim another host or scheme to Next.js
                // (redirect targets, absolute URLs, the Server Action origin
                // check), as with next start. Said loudly.
                ForwardedHeaders::Pass if !host.is_loopback() => tracing::warn!(
                    %host,
                    "--pass-forwarded-headers: X-Forwarded-* headers are passed through from \
                     every client (as next start); prefer --trusted-proxy <proxy address>"
                ),
                ForwardedHeaders::Pass => tracing::info!(
                    "X-Forwarded-* headers are passed through from every client (as next start); \
                     a reverse proxy must overwrite them, or use --trusted-proxy"
                ),
                ForwardedHeaders::TrustedProxies(ranges) => tracing::info!(
                    proxies = ranges.len(),
                    "X-Forwarded-* headers kept only from trusted proxies"
                ),
                ForwardedHeaders::Strip => {
                    tracing::info!("X-Forwarded-* headers removed from every request")
                }
                ForwardedHeaders::Unconfigured => tracing::info!(
                    "X-Forwarded-* headers removed from every request (no forwarded-header \
                     policy): behind a reverse proxy, pass --trusted-proxy <its address or CIDR>"
                ),
            }
            if nextrs_runtime::TEST_HOOKS_COMPILED {
                tracing::error!(
                    "this binary was built with test-only runtime hooks (a cargo test or \
                     --all-targets build): do not serve traffic with it; use a release build"
                );
            }
            let network = net.config()?;
            if let Some(network) = &network {
                for destination in &network.tls_insecure {
                    tracing::warn!(
                        %destination,
                        "--net-tls-insecure: TLS connections to this destination may skip certificate verification when the application asks (rejectUnauthorized: false)"
                    );
                }
                for (range, address, service) in network.policy.allowed_metadata_addresses() {
                    tracing::warn!(
                        %range,
                        %address,
                        service,
                        "--net-allow-addr covers a cloud instance-metadata address: on a host that \
                         serves it, application code can read the instance's credentials through \
                         any --net-allow destination that resolves to it; narrow the range unless \
                         this is intended"
                    );
                }
            }
            let started = std::time::Instant::now();
            let info = nextrs_adapter::inspect_with(
                &path,
                &InspectOptions {
                    ignore_adapter_output,
                },
            )?;
            // Before the executor loads the build's code: a build of another
            // Next.js major fails there with errors that do not name the
            // cause (or, worse, half works).
            if let Some(d) = info
                .diagnostics
                .iter()
                .find(|d| d.code == nextrs_adapter::UNSUPPORTED_VERSION_CODE)
            {
                if !allow_unsupported {
                    return Err(format!(
                        "{}\npass --allow-unsupported to start anyway (behaviour is undefined)",
                        d.message
                    )
                    .into());
                }
                tracing::warn!(message = %d.message, "starting an unsupported Next.js build (--allow-unsupported)");
            }
            // Next prints the same warning when it loads such a config.
            if let Some(d) = info
                .diagnostics
                .iter()
                .find(|d| d.code == "i18n-app-router")
            {
                tracing::warn!(message = %d.message, "i18n config with App Router routes");
            }
            let image_options = images.options(network.clone(), &info.project_dir)?;
            if let Some(config) = &info.images
                && (!config.remote_patterns.is_empty() || !config.domains.is_empty())
                && network.is_none()
            {
                tracing::warn!(
                    "images.remotePatterns is configured but no --net-allow: remote images answer 400"
                );
            }
            let executor = match js_runtime {
                JsRuntime::None => None,
                JsRuntime::EmbeddedV8 => {
                    let mut config =
                        ExecutorConfig::new(info.project_dir.clone(), info.dist_dir.clone());
                    config.limits = limits.executor_limits();
                    let native_caches = native_cache_bytes(
                        &memory,
                        limits.prerender_cache,
                        resources.native_buffer_budget,
                    );
                    apply_heap_limit(&mut config.limits, &memory, native_caches)?;
                    apply_reclamation(&mut config.limits, &memory);
                    resources.apply(&mut config.limits)?;
                    config.build_route_cache = info.route_cache_files();
                    if let Some(root) = &info.workspace_root {
                        tracing::info!(
                            packages = %root.join("node_modules").display(),
                            "monorepo build: the workspace root's packages are readable"
                        );
                        config.workspace_dir = Some(root.clone());
                    }
                    if let Some(network) = &network {
                        let allow: Vec<String> = network
                            .policy
                            .allow
                            .iter()
                            .map(ToString::to_string)
                            .collect();
                        tracing::info!(allow = %allow.join(", "), "outbound fetch enabled");
                    }
                    config.network = network;
                    config.cache = cache.config(config.fs_policy().read_roots())?;
                    if allow_traced_files {
                        // Computed once: what is logged is what the read
                        // policy grants. Never anything in a cache directory.
                        let excluded: Vec<PathBuf> = config
                            .cache
                            .as_ref()
                            .and_then(|c| c.dir.clone())
                            .into_iter()
                            .chain(image_options.cache.dir.clone())
                            .collect();
                        let grants = config.traced_file_grants(&excluded);
                        report_traced_files(&config.project_dir, &grants);
                        config.traced_files = Some(grants);
                    }
                    match &config.cache {
                        Some(cache) => tracing::info!(
                            persistent = cache.dir.is_some(),
                            dir = %cache.dir.as_deref().map(|d| d.display().to_string()).unwrap_or_default(),
                            "shared data cache enabled"
                        ),
                        None => tracing::info!(
                            "shared data cache disabled (Next's per-isolate default)"
                        ),
                    }
                    // next start reads the Server Actions key from the
                    // environment before the build's manifest; a
                    // deployment that sets it must get the same key here.
                    // Logged by name only.
                    const ACTION_KEY: &str = "NEXT_SERVER_ACTIONS_ENCRYPTION_KEY";
                    if let Ok(value) = std::env::var(ACTION_KEY) {
                        config.env.insert(ACTION_KEY.to_owned(), value);
                        tracing::info!("{ACTION_KEY} is set; Server Actions use it");
                    }
                    if !load_env
                        && let Some(warning) = unloaded_env_files(&info.project_dir, &js_env)
                    {
                        tracing::warn!("{warning}");
                    }
                    for name in js_env {
                        match std::env::var(&name) {
                            Ok(value) => {
                                config.env.insert(name, value);
                            }
                            Err(_) => tracing::warn!(%name, "--js-env variable is not set"),
                        }
                    }
                    if load_env {
                        config.env = load_env_files(&info.project_dir, &config.env)?;
                    }
                    // next start's base server assigns its deployment ID to
                    // process.env.NEXT_DEPLOYMENT_ID before any route runs
                    // (an empty string without one); Next's server code
                    // reads it from there. With runtimeServerDeploymentId it
                    // reads the variable instead, and refuses to start
                    // without it.
                    let deployment = &info.config.deployment;
                    let passed = config.env.get(DEPLOYMENT_ID_ENV).cloned();
                    let id = deployment.server_id(passed.as_deref())?;
                    if let Some(passed) = passed.filter(|p| *p != id) {
                        tracing::warn!(
                            passed = %passed,
                            deployment_id = %id,
                            "{DEPLOYMENT_ID_ENV} (from --js-env or, with --load-env, an env \
                             file) replaced by the build's deploymentId, as next start replaces it"
                        );
                    }
                    if !id.is_empty() {
                        tracing::info!(deployment_id = %id, "deployment ID");
                    }
                    config.env.insert(DEPLOYMENT_ID_ENV.to_owned(), id);
                    // next start sets these from the address it listens
                    // on before any route runs (start-server.js): Next's
                    // default metadataBase reads PORT, and Server Action
                    // redirects fetch their target from the origin (served
                    // in-process here). They replace --js-env values.
                    for (name, value) in listen_env(host, port) {
                        if let Some(passed) = config.env.get(name).filter(|p| **p != value) {
                            tracing::warn!(
                                passed = %passed,
                                value = %value,
                                "{name} (from --js-env or, with --load-env, an env file) \
                                 replaced by the listening address, as next start replaces it"
                            );
                        }
                        config.env.insert(name.to_owned(), value);
                    }
                    if let Some(flags) = &limits.v8_flags {
                        let flags: Vec<String> =
                            flags.split_whitespace().map(str::to_owned).collect();
                        let unsafe_flags =
                            nextrs_runtime::check_v8_flags(&flags, limits.allow_unsafe_v8_flags)?;
                        let unknown = nextrs_runtime::set_v8_flags(&flags);
                        if !unknown.is_empty() {
                            return Err(format!("unknown V8 flags: {}", unknown.join(" ")).into());
                        }
                        tracing::warn!(flags = %flags.join(" "), "experimental V8 flags set");
                        if !unsafe_flags.is_empty() {
                            tracing::error!(
                                flags = %unsafe_flags.join(" "),
                                "V8 flags outside the tuning set accepted \
                                 (--allow-unsafe-v8-flags): not for production"
                            );
                        }
                        // V8 applies these after the embedder's constraints.
                        // Only a limit actually applied is overridden: the
                        // default under no container leaves V8's own sizing.
                        if (config.limits.heap_limit_bytes.is_some()
                            || config.limits.heap_memory_bytes.is_some())
                            && flags.iter().any(|f| {
                                let f = f.trim_start_matches('-').replace('_', "-");
                                ["max-old-space-size", "max-semi-space-size", "max-heap-size"]
                                    .iter()
                                    .any(|k| f.starts_with(k))
                            })
                        {
                            tracing::warn!(
                                "--v8-flags heap sizing overrides --js-heap-limit; the log line \
                                 'V8 heap limit in effect' shows the result"
                            );
                        }
                    }
                    let executor = Executor::start(config)?;
                    tracing::info!(
                        ready_ms = started.elapsed().as_millis() as u64,
                        isolates = executor.limits().isolates,
                        "embedded V8 executor ready"
                    );
                    warn_default_heap(&executor, &memory, native_caches);
                    Some(executor)
                }
            };
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let max_request_body = limits.max_request_body.saturating_mul(1024 * 1024);
            // A custom handler's module state is per isolate, as next
            // start's is per process: N isolates are N instances to it.
            if let Some(executor) = &executor
                && executor.limits().isolates > 1
                && let Some(d) = info.diagnostics.iter().find(|d| d.code == "cache-handlers")
            {
                tracing::warn!(
                    isolates = executor.limits().isolates,
                    message = %d.message,
                    "custom cache handlers with more than one isolate"
                );
            }
            if let Some(executor) = &executor
                && !executor.has_shared_cache()
            {
                let isr = info.prerenders.iter().any(|p| p.revalidate.is_some());
                if (isr || info.server_actions.count > 0) && executor.limits().isolates > 1 {
                    // Each isolate would keep its own pages and tags: one
                    // isolate serves a page another regenerated, or old
                    // data after a Server Action revalidated it.
                    let message = "--no-shared-cache with more than one isolate: ISR pages and \
                                   revalidations by Server Actions would differ between \
                                   isolates; use the shared cache or --isolates 1";
                    if !allow_unsupported {
                        return Err(format!("{message} (or pass --allow-unsupported)").into());
                    }
                    tracing::warn!("{message}");
                } else if isr {
                    tracing::warn!(
                        "--no-shared-cache: ISR pages are regenerated in memory only (lost on \
                         restart), as with next start's default handler minus its disk copy"
                    );
                }
            }
            if executor.is_some() && info.server_actions.count > 0 {
                // Two limits apply to an action body: NextRS's own
                // (--max-request-body, enforced before JavaScript runs) and
                // Next's serverActions.bodySizeLimit (enforced by Next's
                // action handler). The lower one is the effective limit.
                let next_limit = info.server_actions.body_size_limit;
                tracing::info!(
                    actions = info.server_actions.count,
                    next_body_limit = next_limit,
                    nextrs_body_limit = max_request_body,
                    effective = next_limit.min(max_request_body),
                    "Server Actions enabled"
                );
                if !executor.as_ref().is_some_and(|e| e.has_shared_cache()) {
                    tracing::warn!(
                        "--no-shared-cache: revalidatePath/revalidateTag/updateTag called by \
                         Server Actions stay inside one isolate, and prerendered pages are not \
                         refreshed after them"
                    );
                }
                if next_limit > max_request_body {
                    tracing::warn!(
                        "serverActions.bodySizeLimit ({}) is above --max-request-body ({} MiB): \
                         action bodies over {max_request_body} bytes get a 413 from NextRS; \
                         raise --max-request-body to accept what Next accepts",
                        info.server_actions
                            .body_size_limit_config
                            .as_deref()
                            .unwrap_or("1 MB"),
                        limits.max_request_body
                    );
                }
            }
            let compression_cache = Arc::new(nextrs_server::CompressionCache::with_capacity(
                memory.compression_cache_mib.saturating_mul(1024 * 1024),
            ));
            let reclaim_policy = memory.reclaim_policy();
            if reclaim_policy.is_enabled() {
                tracing::info!(
                    profile = ?limits.profile,
                    idle_seconds = memory.reclaim_idle.map_or(0.0, |d| d.as_secs_f64()),
                    pressure_percent = memory.pressure_percent.unwrap_or(0.0),
                    "memory reclamation enabled"
                );
            }
            runtime.block_on(async move {
                let http_metrics = HttpMetrics::new();
                let reclaim_stats = Arc::new(ReclaimStats::default());
                let _reclaimer = nextrs_server::reclaim::spawn(
                    reclaim_policy,
                    http_metrics.clone(),
                    executor.clone(),
                    reclaim_stats.clone(),
                );
                let native_buffers = resources.native_buffer_budget();
                let prerender_store = limits.prerender_cache.map(|mib| {
                    tracing::info!(
                        cache_mib = mib,
                        "prerendered output served from the build files (--prerender-cache)"
                    );
                    nextrs_server::PrerenderStore::new(mib.saturating_mul(1024 * 1024))
                });
                let options = ServerOptions {
                    allow_unsupported,
                    skip_middleware,
                    ignore_skip_proxy_url_normalize,
                    executor: executor.clone(),
                    max_request_body,
                    forwarded: forwarded.clone(),
                    listen: SocketAddr::new(host, port),
                    images: image_options,
                    compression_cache: compression_cache.clone(),
                    metrics: http_metrics.clone(),
                    native_buffer_budget: native_buffers.clone(),
                    prerender_store: prerender_store.clone(),
                };
                let (app, image_stats) = nextrs_server::app_with_stats(&info, &options).await?;
                // The server keeps what it needs from the build's metadata;
                // the parsed manifests (paths and headers of every
                // prerendered file, routes, rules) are not used again.
                // Freeing them, and returning that memory to the system once,
                // keeps idle memory from holding a second copy (RE-5B:
                // about half of the per-route metadata at 10 000 routes).
                let build_id = info.build_id.clone();
                drop(info);
                nextrs_runtime::release_free_memory();
                if let Some(metrics_addr) = limits.metrics_addr {
                    let sources = MetricsSources {
                        executor: executor.clone(),
                        images: image_stats,
                        compression: Some(compression_cache.clone()),
                        http: http_metrics.clone(),
                        ready_min_isolates: limits.ready_min_isolates,
                        reclaim: reclaim_policy.is_enabled().then(|| reclaim_stats.clone()),
                        native_buffers: native_buffers.clone(),
                        prerender: prerender_store.clone(),
                    };
                    if !metrics_addr.ip().is_loopback() {
                        tracing::warn!(%metrics_addr, "serving metrics on a non-loopback address");
                    }
                    let listener = tokio::net::TcpListener::bind(metrics_addr).await?;
                    tracing::info!(%metrics_addr, "metrics listening");
                    // Bounded like the main listener (header and write
                    // deadlines, a small connection cap), not plain
                    // `axum::serve`, which sets no deadline at all.
                    tokio::spawn(async move {
                        let _ = nextrs_server::serve_metrics(listener, sources).await;
                    });
                }
                let addr = SocketAddr::new(host, port);
                if !host.is_loopback() {
                    tracing::warn!(%addr, "binding a non-loopback address; NextRS is experimental");
                }
                let listener = tokio::net::TcpListener::bind(addr).await?;
                tracing::info!(
                    %addr,
                    %build_id,
                    ready_ms = started.elapsed().as_millis() as u64,
                    "nextrs ready"
                );
                nextrs_server::serve(
                    listener,
                    app,
                    limits.serve_options(http_metrics),
                    shutdown_signal(),
                )
                .await?;
                // Connections are drained (or the grace period is over);
                // now let the isolates finish and stop.
                if let Some(executor) = executor {
                    tracing::info!("stopping JavaScript isolates");
                    tokio::task::spawn_blocking(move || executor.shutdown()).await?;
                }
                tracing::info!("nextrs stopped");
                Ok::<_, Box<dyn std::error::Error>>(())
            })
        }
    }
}

fn render_report(info: &BuildInfo) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let detected = |yes: bool| if yes { "detected" } else { "not detected" };
    let _ = writeln!(out, "NextRS Inspector\n");
    let _ = writeln!(out, "Project:          {}", info.project_dir.display());
    if let Some(root) = &info.workspace_root {
        let _ = writeln!(out, "Workspace root:   {} (monorepo)", root.display());
    }
    match &info.next_version {
        Some(v) => {
            let _ = writeln!(out, "Next.js version:  {} (from {})", v.version, v.source);
        }
        None => {
            let _ = writeln!(out, "Next.js version:  unknown");
        }
    }
    let _ = writeln!(out, "Build ID:         {}", info.build_id);
    let source = match info.source {
        MetadataSource::AdapterApi => "Deployment Adapter API (.next/nextrs/build-output.json)",
        MetadataSource::InternalManifests => "internal .next manifests (undocumented)",
    };
    let _ = writeln!(out, "Metadata source:  {source}");
    let _ = writeln!(out, "App Router:       {}", detected(info.routers.app));
    let _ = writeln!(out, "Pages Router:     {}", detected(info.routers.pages));

    let _ = writeln!(out, "\nRoutes:");
    let width = info.routes.iter().map(|r| r.page.len()).max().unwrap_or(0);
    for route in &info.routes {
        let kind = match route.kind {
            RouteKind::AppPage => "page",
            RouteKind::AppRoute => "route handler",
            RouteKind::PagesPage => "pages page",
            RouteKind::PagesApi => "pages api",
        };
        let rendering = match &route.rendering {
            Rendering::Static => "prerendered".to_owned(),
            Rendering::Revalidated { seconds } => format!("ISR (revalidate {seconds}s)"),
            Rendering::Dynamic => "dynamic".to_owned(),
            Rendering::Unknown { reason } => format!("uncertain: {reason}"),
        };
        let mut notes = Vec::new();
        if route.internal {
            notes.push("framework".to_owned());
        }
        if route.runtime == Runtime::Edge {
            notes.push("edge runtime".to_owned());
        }
        if let Matcher::Pattern { params, .. } = &route.matcher {
            notes.push(format!("params: {}", params.join(", ")));
        }
        if let Some(p) = info.prerender(&route.page) {
            let mut stored = Vec::new();
            if p.html.is_some() {
                stored.push("html".to_owned());
            }
            if p.rsc.is_some() {
                stored.push("rsc".to_owned());
            }
            if !p.segments.is_empty() {
                stored.push(format!("{} segments", p.segments.len()));
            }
            notes.push(format!("stored: {}", stored.join(" + ")));
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  ({})", notes.join("; "))
        };
        let _ = writeln!(
            out,
            "  {:<width$}  {:<13}  {rendering}{notes}",
            route.page, kind
        );
    }

    let needs_js: Vec<&str> = info
        .routes
        .iter()
        .filter(|r| !r.internal && r.rendering != Rendering::Static)
        .map(|r| r.page.as_str())
        .collect();
    let node_runtime = info
        .routes
        .iter()
        .any(|r| r.runtime == Runtime::Nodejs && r.rendering != Rendering::Static);
    let _ = writeln!(out, "\nRuntime requirements:");
    if needs_js.is_empty() {
        let _ = writeln!(
            out,
            "  JavaScript execution: not required (fully prerendered)"
        );
    } else {
        let _ = writeln!(
            out,
            "  JavaScript execution: required for {} route(s): {}",
            needs_js.len(),
            needs_js.join(", ")
        );
    }
    let _ = writeln!(
        out,
        "  Node.js APIs:         {}",
        if node_runtime {
            "required (nodejs-runtime handlers take IncomingMessage/ServerResponse); not provided by NextRS Phase 0"
        } else {
            "not required by any non-static route"
        }
    );
    let _ = writeln!(
        out,
        "  NextRS serves: /_next/static, public/, prerendered HTML/RSC/segments and Pages Router HTML;\n  dynamic App Router and Pages Router routes with --js-runtime embedded-v8 (experimental)"
    );

    let _ = writeln!(out, "\nDiagnostics:");
    let mut diagnostics: Vec<_> = info.diagnostics.iter().collect();
    diagnostics.sort_by_key(|d| std::cmp::Reverse(d.severity));
    for d in diagnostics {
        let level = match d.severity {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Unsupported => "unsupported",
        };
        let _ = writeln!(out, "  [{level}] {}: {}", d.code, d.message);
    }
    out
}

/// `--load-env`: `explicit` (the environment so far) with the project's env
/// files loaded into it (`env_files`). Logs file names, counts and variable
/// names, never values. A file NextRS refuses to read fails startup.
fn load_env_files(
    project_dir: &Path,
    explicit: &std::collections::BTreeMap<String, String>,
) -> Result<std::collections::BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let loaded = env_files::load(project_dir, explicit, &env_files::host_environment)?;
    let names = |set: &std::collections::BTreeSet<String>| {
        set.iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if loaded.already_processed {
        tracing::warn!(
            "--load-env: __NEXT_PROCESSED_ENV is set, so no env file is loaded (as next start)"
        );
    } else if loaded.files.is_empty() {
        tracing::info!("--load-env: the project has no .env files");
    } else {
        let read: Vec<&str> = loaded
            .files
            .iter()
            .filter(|file| !loaded.failed.iter().any(|(failed, _)| failed == *file))
            .copied()
            .collect();
        tracing::info!(
            files = %read.join(", "),
            variables = loaded.loaded.len(),
            "--load-env: environment files loaded"
        );
    }
    for (file, reason) in &loaded.failed {
        tracing::error!(
            file,
            reason,
            "--load-env: file skipped, as next start skips it (its variables are not set)"
        );
    }
    if !loaded.overridden.is_empty() {
        tracing::info!(
            variables = %names(&loaded.overridden),
            "--load-env: explicit values (--js-env, NODE_ENV) take precedence over the env files"
        );
    }
    if !loaded.host_shadowed.is_empty() {
        tracing::warn!(
            variables = %names(&loaded.host_shadowed),
            "--load-env: also set in the host environment, but not passed with --js-env; \
             NextRS uses the env file's value (next start would use the host's): pass \
             --js-env NAME to use the host's"
        );
    }
    if !loaded.host_references.is_empty() {
        tracing::warn!(
            variables = %names(&loaded.host_references),
            "--load-env: referenced as $NAME in an env file and set only in the host \
             environment; NextRS expands them without the host's value (next start would \
             use it): pass --js-env NAME to use it"
        );
    }
    Ok(loaded.env)
}

/// What `--allow-traced-files` grants and refuses (paths relative to the
/// project, never contents): a summary at info, every path at debug.
fn report_traced_files(project_dir: &Path, grants: &nextrs_runtime::TracedGrants) {
    let relative = |path: &Path| {
        path.strip_prefix(project_dir)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    let shown: Vec<String> = grants
        .files
        .iter()
        .take(10)
        .map(|f| relative(&f.path))
        .collect();
    tracing::info!(
        files = grants.files.len(),
        first = %shown.join(", "),
        "--allow-traced-files: project files listed in the build's traces are readable \
         (all of them at debug level)"
    );
    for file in &grants.files {
        tracing::debug!(file = %relative(&file.path), "--allow-traced-files: granted");
    }
    if grants.files.len() > 100 {
        tracing::warn!(
            files = grants.files.len(),
            "--allow-traced-files: the build's traces list many project files; check that \
             each may be read by server code (RUST_LOG=nextrs=debug lists them)"
        );
    }
    if !grants.refused.is_empty() {
        let shown: Vec<String> = grants
            .refused
            .iter()
            .take(10)
            .map(|(p, reason)| format!("{} ({reason})", relative(p)))
            .collect();
        tracing::warn!(
            refused = grants.refused.len(),
            first = %shown.join(", "),
            "--allow-traced-files: traced project files not granted"
        );
    }
    if grants.over_limit > 0 {
        tracing::warn!(
            not_examined = grants.over_limit,
            limit = nextrs_runtime::MAX_TRACED_GRANTS,
            "--allow-traced-files: more traced files than the limit; the rest are not readable"
        );
    }
}

/// The warning `nextrs start` logs when the project has `.env` files that
/// define variables not passed with `--js-env`: next start loads them at
/// runtime, NextRS does not. Names only: values are never read (doctor's
/// reader, which also refuses files linked outside the project).
fn unloaded_env_files(project_dir: &Path, js_env: &[String]) -> Option<String> {
    let (files, names) = doctor::env_file_names(project_dir);
    let missing: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| !js_env.iter().any(|passed| passed == name))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let shown = missing.len().min(10);
    let more = if missing.len() > shown {
        format!(" and {} more", missing.len() - shown)
    } else {
        String::new()
    };
    Some(format!(
        "{} define {}{more}, which server code does not see: NextRS does not load .env files \
         (next start does); pass each variable it needs with --js-env NAME",
        files.join(", "),
        missing[..shown].join(", ")
    ))
}

/// `process.env.PORT` and `process.env.__NEXT_PRIVATE_ORIGIN` as next
/// start's start-server sets them once it listens: the port, and
/// `http://<host>:<port>` with `localhost` for an unspecified IPv4 address
/// (`0.0.0.0`), `[::1]` for `::`, and IPv6 addresses in brackets. Nothing
/// for port 0 (the port is chosen when the socket binds, after the
/// isolates start).
fn listen_env(host: IpAddr, port: u16) -> Vec<(&'static str, String)> {
    if port == 0 {
        return Vec::new();
    }
    let hostname = match host {
        IpAddr::V4(v4) if v4.is_unspecified() => "localhost".to_owned(),
        IpAddr::V6(v6) if v6.is_unspecified() => "[::1]".to_owned(),
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    vec![
        ("PORT", port.to_string()),
        ("__NEXT_PRIVATE_ORIGIN", format!("http://{hostname}:{port}")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    // HTTP-04 (defaults): no flag means nobody's forwarded headers are
    // trusted; trusting every client must be spelled out.
    #[test]
    fn forwarded_headers_are_untrusted_unless_configured() {
        let policy = |trusted: &[&str], strip: bool, pass: bool| {
            ProxyArgs {
                trusted_proxy: trusted.iter().map(|s| (*s).to_owned()).collect(),
                strip_forwarded_headers: strip,
                pass_forwarded_headers: pass,
            }
            .policy()
            .unwrap()
        };
        assert!(matches!(
            policy(&[], false, false),
            ForwardedHeaders::Unconfigured
        ));
        assert!(matches!(policy(&[], true, false), ForwardedHeaders::Strip));
        assert!(matches!(policy(&[], false, true), ForwardedHeaders::Pass));
        assert!(matches!(
            policy(&["10.0.0.0/8"], false, false),
            ForwardedHeaders::TrustedProxies(r) if r.len() == 1
        ));
        // The flags exclude each other.
        for args in [
            &["--pass-forwarded-headers", "--strip-forwarded-headers"][..],
            &["--pass-forwarded-headers", "--trusted-proxy", "10.0.0.1"],
        ] {
            let mut argv = vec!["nextrs", "start", "."];
            argv.extend_from_slice(args);
            assert!(Cli::try_parse_from(argv).is_err(), "{args:?}");
        }
    }

    /// next start 16.4.6 (`start-server.js`): `-H 127.0.0.1 -p 5801` gives
    /// `PORT=5801` and `__NEXT_PRIVATE_ORIGIN=http://127.0.0.1:5801`.
    #[test]
    fn listen_env_matches_next_start() {
        let env = |host: &str, port| {
            listen_env(host.parse().unwrap(), port)
                .into_iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            env("127.0.0.1", 5801),
            ["PORT=5801", "__NEXT_PRIVATE_ORIGIN=http://127.0.0.1:5801"]
        );
        assert_eq!(
            env("0.0.0.0", 3000),
            ["PORT=3000", "__NEXT_PRIVATE_ORIGIN=http://localhost:3000"]
        );
        assert_eq!(
            env("::", 3000),
            ["PORT=3000", "__NEXT_PRIVATE_ORIGIN=http://[::1]:3000"]
        );
        assert_eq!(
            env("::1", 8080),
            ["PORT=8080", "__NEXT_PRIVATE_ORIGIN=http://[::1]:8080"]
        );
        assert!(env("127.0.0.1", 0).is_empty());
    }

    #[test]
    fn env_files_not_passed_with_js_env_are_named_at_start() {
        let dir = std::env::temp_dir().join(format!("nextrs-cli-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(unloaded_env_files(&dir, &[]), None);
        std::fs::write(
            dir.join(".env.production"),
            "DATABASE_URL=postgres://app:hunter2@db/app\nNEXT_PUBLIC_SITE=https://x\nAPI_KEY=secret\n",
        )
        .unwrap();
        let warning = unloaded_env_files(&dir, &[]).unwrap();
        assert!(warning.contains(".env.production"), "{warning}");
        assert!(warning.contains("API_KEY, DATABASE_URL"), "{warning}");
        // Names only: no value, and not the inlined NEXT_PUBLIC_ one.
        assert!(
            !warning.contains("hunter2") && !warning.contains("secret"),
            "{warning}"
        );
        assert!(!warning.contains("NEXT_PUBLIC_SITE"), "{warning}");
        let passed = ["API_KEY".to_owned(), "DATABASE_URL".to_owned()];
        assert_eq!(unloaded_env_files(&dir, &passed), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_env_files_keeps_explicit_values_and_adds_the_files() {
        let dir = std::env::temp_dir().join(format!("nextrs-cli-load-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".env.production"),
            "NODE_ENV=development\nAPI_URL=https://api.test\nTOKEN=from-file\n",
        )
        .unwrap();
        let explicit = std::collections::BTreeMap::from([
            ("NODE_ENV".to_owned(), "production".to_owned()),
            ("TOKEN".to_owned(), "explicit".to_owned()),
        ]);
        let env = load_env_files(&dir, &explicit).unwrap();
        assert_eq!(env["NODE_ENV"], "production");
        assert_eq!(env["TOKEN"], "explicit");
        assert_eq!(env["API_URL"], "https://api.test");
        assert_eq!(env["__NEXT_PROCESSED_ENV"], "true");
        // No env files: the explicit environment, unchanged.
        std::fs::remove_file(dir.join(".env.production")).unwrap();
        assert_eq!(load_env_files(&dir, &explicit).unwrap(), explicit);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    use super::create_private_dir;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn cache_directories_are_created_private() {
        let base = std::env::temp_dir().join(format!("nextrs-cli-dir-{}", std::process::id()));
        let dir = base.join("a/b/cache");
        create_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&base.join("a")), 0o700);
        // An existing directory is left as the operator made it.
        let existing = base.join("existing");
        std::fs::create_dir(&existing).unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o750)).unwrap();
        create_private_dir(&existing).unwrap();
        assert_eq!(mode(&existing), 0o750);
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// R5-6: SECONDS options take finite values from 0 to one year. Values
    /// past the range of `Duration` panicked at start; negative and NaN
    /// values turned the timeout off.
    #[test]
    fn seconds_options_are_validated() {
        for value in ["0", "0.001", "0.5", "60", "31536000", "-0"] {
            assert!(parse_seconds(value).is_ok(), "{value}");
        }
        for value in [
            "-1", "NaN", "nan", "inf", "-inf", "1e30", "31536001", "", "ten", "1e-12", "0.0009",
        ] {
            assert!(parse_seconds(value).is_err(), "{value}");
        }
        let parse = |args: &[&str]| {
            let mut argv = vec!["nextrs", "start", "."];
            argv.extend_from_slice(args);
            Cli::try_parse_from(argv)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        for flag in [
            "--request-timeout",
            "--queue-timeout",
            "--js-stall-timeout",
            "--js-bootstrap-timeout",
            "--write-timeout",
            "--shutdown-grace",
            "--net-timeout",
            "--net-body-timeout",
            "--net-connect-timeout",
            "--image-timeout",
            "--memory-reclaim-idle",
            "--native-buffer-wait",
        ] {
            // --native-buffer-wait needs the budget it waits for.
            let with: &[&str] = if flag == "--native-buffer-wait" {
                &["--native-buffer-budget", "8"]
            } else {
                &[]
            };
            assert!(parse(&[&[flag, "5"], with].concat()).is_ok(), "{flag}");
            for bad in ["1e30", "inf", "NaN", "-1"] {
                let value = format!("{flag}={bad}");
                let error = parse(&[&[value.as_str()], with].concat()).unwrap_err();
                assert!(error.contains("seconds"), "{flag} {bad}: {error}");
            }
        }
        assert!(seconds(0.0).is_none());
        assert_eq!(seconds(2.5), Some(Duration::from_millis(2500)));
    }

    /// RT-03: the acknowledgment flag exists only with --v8-flags.
    #[test]
    fn unsafe_v8_flags_acknowledgment_needs_v8_flags() {
        let parse = |args: &[&str]| {
            let mut argv = vec!["nextrs", "start", "."];
            argv.extend_from_slice(args);
            Cli::try_parse_from(argv).map(|_| ())
        };
        assert!(parse(&["--allow-unsafe-v8-flags"]).is_err());
        assert!(parse(&["--v8-flags=--perf-basic-prof", "--allow-unsafe-v8-flags"]).is_ok());
    }

    mod resource_controls {
        use super::super::{Cli, Command};
        use clap::Parser;
        use nextrs_runtime::Limits;
        use std::time::Duration;

        fn limits(args: &[&str]) -> Result<Limits, String> {
            let mut argv = vec!["nextrs", "start", "."];
            argv.extend_from_slice(args);
            let cli = Cli::try_parse_from(argv).map_err(|e| e.to_string())?;
            match cli.command {
                Command::Start { resources, .. } => {
                    let mut limits = Limits::default();
                    resources.apply(&mut limits)?;
                    Ok(limits)
                }
                _ => unreachable!("parsed a start command"),
            }
        }

        /// The allocator trim after an isolate replacement follows memory
        /// reclamation: on with idle or pressure reclamation (flag or
        /// profile), off without it, including under the default profile.
        #[test]
        fn the_trim_after_a_replacement_follows_memory_reclamation() {
            let trims = |args: &[&str]| {
                let mut argv = vec!["nextrs", "start", "."];
                argv.extend_from_slice(args);
                let Command::Start { limits: args, .. } =
                    Cli::try_parse_from(argv).unwrap().command
                else {
                    unreachable!("parsed a start command")
                };
                let mut l = Limits::default();
                super::super::apply_reclamation(&mut l, &args.memory().unwrap());
                l.trim_after_replacement
            };
            assert!(!trims(&[]));
            assert!(!trims(&["--profile", "performance"]));
            assert!(trims(&["--profile", "balanced"]));
            assert!(trims(&["--profile", "low-memory"]));
            assert!(trims(&["--memory-reclaim-idle", "30"]));
            assert!(trims(&["--memory-pressure-reclaim", "90"]));
            assert!(!trims(&["--memory-reclaim-idle", "0"]));
            assert!(!trims(&[
                "--profile",
                "balanced",
                "--memory-reclaim-idle",
                "0",
                "--memory-pressure-reclaim",
                "0"
            ]));
            assert!(trims(&[
                "--profile",
                "balanced",
                "--memory-reclaim-idle",
                "0"
            ]));
        }

        #[test]
        fn everything_is_off_by_default() {
            let l = limits(&[]).unwrap();
            assert!(l.memory_admission.is_none());
            assert!(l.external_memory_limit_bytes.is_none());
        }

        // The experimental controls stay opt-in under every profile: a
        // profile sets memory settings only, never one of these.
        #[test]
        fn no_profile_turns_on_an_experimental_control() {
            for profile in [
                None,
                Some("performance"),
                Some("balanced"),
                Some("low-memory"),
            ] {
                let mut argv = vec!["nextrs", "start", "."];
                if let Some(p) = profile {
                    argv.extend_from_slice(&["--profile", p]);
                }
                let Command::Start {
                    limits: args,
                    resources,
                    ..
                } = Cli::try_parse_from(argv).unwrap().command
                else {
                    unreachable!("parsed a start command")
                };
                let mut l = Limits::default();
                resources.apply(&mut l).unwrap();
                super::super::apply_heap_limit(&mut l, &args.memory().unwrap(), 0).unwrap();
                assert!(
                    l.memory_admission.is_none(),
                    "{profile:?}: memory admission"
                );
                assert!(
                    l.external_memory_limit_bytes.is_none(),
                    "{profile:?}: ArrayBuffer budget"
                );
                assert!(
                    l.young_semi_space_floor_bytes.is_none(),
                    "{profile:?}: young generation"
                );
                assert!(
                    resources.native_buffer_budget().is_none(),
                    "{profile:?}: native buffer budget"
                );
                assert!(
                    args.prerender_cache.is_none(),
                    "{profile:?}: prerender cache"
                );
            }
        }

        #[test]
        fn the_native_buffer_budget_is_off_unless_given() {
            let parse = |args: &[&str]| {
                let mut argv = vec!["nextrs", "start", "."];
                argv.extend_from_slice(args);
                match Cli::try_parse_from(argv).map(|c| c.command) {
                    Ok(Command::Start { resources, .. }) => {
                        Ok(resources.native_buffer_budget().map(|b| b.total_bytes()))
                    }
                    Ok(_) => unreachable!(),
                    Err(e) => Err(e.to_string()),
                }
            };
            assert_eq!(parse(&[]).unwrap(), None);
            assert_eq!(
                parse(&["--native-buffer-budget", "32"]).unwrap(),
                Some(32 * 1024 * 1024)
            );
            assert!(parse(&["--native-buffer-wait", "1"]).is_err());
            assert!(limits(&["--native-buffer-budget", "0"]).is_err());
            assert!(
                limits(&["--native-buffer-budget", "8", "--native-buffer-wait", "NaN"]).is_err()
            );
            assert!(limits(&["--memory-admission", "--memory-admission-budget", "0"]).is_err());
        }

        #[test]
        fn the_young_semi_space_floor_needs_a_configured_heap() {
            // `limits()` starts from Limits::default(): no heap configured.
            assert!(
                limits(&["--js-young-semi-space", "8"])
                    .unwrap()
                    .young_semi_space_floor_bytes
                    .is_none()
            );
            assert!(limits(&["--js-young-semi-space", "0"]).is_err());
            assert!(limits(&["--js-young-semi-space", "128"]).is_err());
        }

        #[test]
        fn the_external_memory_limit_is_in_mib() {
            let l = limits(&["--js-external-memory-limit", "48"]).unwrap();
            assert_eq!(l.external_memory_limit_bytes, Some(48 * 1024 * 1024));
            assert!(limits(&["--js-external-memory-limit", "0"]).is_err());
        }

        #[test]
        fn memory_admission_takes_its_settings() {
            let l = limits(&[
                "--memory-admission",
                "--memory-admission-budget",
                "200",
                "--memory-admission-pressure",
                "80",
                "--memory-admission-critical",
                "90",
                "--memory-admission-reserve",
                "3",
                "--memory-admission-max-active",
                "6",
            ])
            .unwrap();
            let a = l.memory_admission.unwrap();
            assert_eq!(a.budget_bytes, Some(200 * 1024 * 1024));
            assert_eq!((a.pressure_percent, a.critical_percent), (80.0, 90.0));
            assert_eq!(a.request_reserve_bytes, 3 * 1024 * 1024);
            assert_eq!(a.pressure_max_active, Some(6));
            // RE-4.1 settings keep RE-4's behaviour unless given.
            assert_eq!(a.accounting, nextrs_runtime::AdmissionAccounting::Sampled);
            assert_eq!(a.emergency_percent, None);
        }

        #[test]
        fn accounting_and_emergency_settings() {
            let l = limits(&[
                "--memory-admission",
                "--memory-admission-budget",
                "200",
                "--memory-admission-accounting",
                "committed",
                "--memory-admission-commitment-ttl",
                "1.5",
                "--memory-admission-emergency",
                "98",
                "--memory-admission-emergency-interval",
                "0",
            ])
            .unwrap();
            let a = l.memory_admission.unwrap();
            assert_eq!(a.accounting, nextrs_runtime::AdmissionAccounting::Committed);
            assert_eq!(a.commitment_ttl, Duration::from_millis(1500));
            assert_eq!(a.emergency_percent, Some(98.0));
            assert_eq!(a.emergency_progress_interval, None);
            let b = limits(&[
                "--memory-admission",
                "--memory-admission-budget",
                "200",
                "--memory-admission-emergency",
                "97",
            ])
            .unwrap()
            .memory_admission
            .unwrap();
            assert_eq!(b.emergency_progress_interval, Some(Duration::from_secs(5)));
            // Below critical, a zero lifetime, a lone interval, NaN.
            for bad in [
                &[
                    "--memory-admission",
                    "--memory-admission-budget",
                    "200",
                    "--memory-admission-emergency",
                    "90",
                ][..],
                &[
                    "--memory-admission",
                    "--memory-admission-budget",
                    "200",
                    "--memory-admission-commitment-ttl",
                    "0",
                ][..],
                &[
                    "--memory-admission",
                    "--memory-admission-emergency-interval",
                    "3",
                ][..],
                &[
                    "--memory-admission",
                    "--memory-admission-budget",
                    "200",
                    "--memory-admission-commitment-ttl",
                    "NaN",
                ][..],
            ] {
                assert!(limits(bad).is_err(), "{bad:?}");
            }
        }

        #[test]
        fn memory_admission_settings_need_the_switch_and_valid_thresholds() {
            assert!(limits(&["--memory-admission-budget", "200"]).is_err());
            assert!(limits(&["--memory-admission", "--memory-admission-pressure", "96"]).is_err());
        }
    }

    /// RES-07: the heap decision for the validation matrix, from synthetic
    /// container figures (the host's own cgroup plays no part).
    mod image_budgets {
        use super::super::{Cli, Command, image_budgets};
        use clap::Parser;

        const MIB: u64 = 1024 * 1024;
        const MACHINE: Option<u64> = Some(16 * 1024 * MIB);

        fn defaults() -> nextrs_server::ImageOptions {
            nextrs_server::ImageOptions::default()
        }

        /// `nextrs start` with `flags`, its image options under `container`.
        fn options(flags: &[&str], container: Option<u64>) -> nextrs_server::ImageOptions {
            let mut argv = vec!["nextrs", "start", "."];
            argv.extend_from_slice(flags);
            let Command::Start { images, .. } = Cli::try_parse_from(argv).unwrap().command else {
                unreachable!("parsed a start command")
            };
            images
                .options_with(None, std::path::Path::new("."), container, MACHINE)
                .unwrap()
        }

        #[test]
        fn without_a_container_the_defaults_apply() {
            let d = defaults();
            for (container, physical) in [
                (None, MACHINE),
                (None, None),
                (Some(32 * 1024 * MIB), MACHINE),
            ] {
                let b = image_budgets(None, None, None, container, physical, &d);
                assert_eq!(
                    (b.memory, b.source, b.decode, b.cache, b.clamped),
                    (1024 * MIB, 512 * MIB, 512 * MIB, 64 * MIB, false),
                    "{container:?} {physical:?}"
                );
            }
        }

        #[test]
        fn a_container_lowers_the_defaults_to_a_quarter_an_eighth_and_a_sixteenth() {
            let d = defaults();
            for (limit, memory, source, cache) in [
                (256, 64, 32, 16),
                (512, 128, 64, 32),
                (1024, 256, 128, 64),
                (2048, 512, 256, 64),
                (4096, 1024, 512, 64),
                (8192, 1024, 512, 64),
            ] {
                let b = image_budgets(None, None, None, Some(limit * MIB), MACHINE, &d);
                assert_eq!(
                    (b.memory, b.source, b.cache),
                    (memory * MIB, source * MIB, cache * MIB),
                    "{limit} MiB"
                );
                // One decode never allocates more than the memory budget.
                assert_eq!(b.decode, (512 * MIB).min(memory * MIB), "{limit} MiB");
                assert_eq!(b.clamped, limit < 4096, "{limit} MiB");
            }
            // A tiny limit still leaves 1 MiB budgets, not zero.
            let b = image_budgets(None, None, None, Some(2 * MIB), MACHINE, &d);
            assert_eq!(
                (b.memory, b.source, b.decode, b.cache),
                (MIB, MIB, MIB, MIB)
            );
        }

        #[test]
        fn the_flags_override_the_clamp() {
            // Under a 256 MiB container, explicit values are used as given.
            let o = options(
                &[
                    "--image-memory-budget",
                    "2048",
                    "--image-source-budget",
                    "700",
                    "--image-cache-max-memory",
                    "128",
                ],
                Some(256 * MIB),
            );
            assert_eq!((o.memory_budget, o.source_budget), (2048 * MIB, 700 * MIB));
            assert_eq!(o.max_decode_bytes, 512 * MIB);
            assert_eq!(o.cache.max_memory_bytes, 128 * MIB);
            // One flag given: the others are still clamped.
            let o = options(&["--image-memory-budget", "100"], Some(256 * MIB));
            assert_eq!((o.memory_budget, o.source_budget), (100 * MIB, 32 * MIB));
            assert_eq!(o.max_decode_bytes, 100 * MIB);
            assert_eq!(o.cache.max_memory_bytes, 16 * MIB);
            // No flags.
            let o = options(&[], Some(256 * MIB));
            assert_eq!(
                (o.memory_budget, o.source_budget, o.max_decode_bytes),
                (64 * MIB, 32 * MIB, 64 * MIB)
            );
            let o = options(&[], None);
            assert_eq!(
                (o.memory_budget, o.source_budget, o.max_decode_bytes),
                (1024 * MIB, 512 * MIB, 512 * MIB)
            );
            assert_eq!(o.cache.max_memory_bytes, 64 * MIB);
            // The profiles do not change the image budgets.
            let o = options(&["--profile", "performance"], Some(512 * MIB));
            assert_eq!((o.memory_budget, o.source_budget), (128 * MIB, 64 * MIB));
        }
    }

    mod heap_budgeting {
        use super::super::{
            HeapLimit, HeapWarning, Limits, MemoryProbe, MemorySettings, Profile,
            apply_heap_limit_with, native_cache_bytes,
        };

        const MIB: u64 = 1024 * 1024;
        const HOST: u64 = 16 * 1024 * MIB;

        fn container(limit_mib: Option<u64>) -> MemoryProbe {
            MemoryProbe {
                cgroup_memory: Some(nextrs_runtime::CgroupMemory {
                    limit: limit_mib.map(|m| m * MIB),
                    limit_kind: limit_mib.map(|_| nextrs_runtime::LimitKind::Max),
                    usage: 0,
                    inactive_file: 0,
                }),
                cgroup_dir: None,
                physical: Some(HOST),
            }
        }

        fn decide(
            heap_limit: Option<HeapLimit>,
            limit_mib: Option<u64>,
            isolates: usize,
        ) -> (Result<Option<HeapWarning>, String>, Limits) {
            let mut memory = MemorySettings::profile(Profile::Performance);
            memory.heap_limit = heap_limit;
            let mut limits = Limits {
                isolates,
                ..Limits::default()
            };
            let caches = native_cache_bytes(&memory, None, None);
            let result = apply_heap_limit_with(&mut limits, &memory, caches, &container(limit_mib));
            (result, limits)
        }

        #[test]
        fn auto_over_the_validation_matrix() {
            // (container MiB or unlimited, isolates, expected)
            let cases: [(Option<u64>, usize, &str); 14] = [
                (Some(256), 1, "ok"),
                (Some(256), 2, "clamped"),
                (Some(256), 4, "refused"),
                (Some(512), 1, "ok"),
                (Some(512), 2, "ok"),
                (Some(512), 4, "clamped"),
                (Some(1024), 1, "ok"),
                (Some(1024), 2, "ok"),
                (Some(1024), 4, "ok"),
                (Some(2048), 1, "ok"),
                (Some(2048), 2, "ok"),
                (Some(2048), 4, "ok"),
                (None, 4, "ok"),
                (Some(128), 1, "refused"),
            ];
            for (limit, isolates, expected) in cases {
                let (result, l) = decide(Some(HeapLimit::Auto), limit, isolates);
                let got = match &result {
                    Err(_) => "refused",
                    Ok(Some(HeapWarning::Clamped)) => "clamped",
                    Ok(None) => "ok",
                    Ok(other) => panic!("{limit:?}/{isolates}: {other:?}"),
                };
                assert_eq!(
                    got, expected,
                    "{limit:?} MiB, {isolates} isolates: {result:?}"
                );
                if let Err(message) = &result {
                    // Says what it needs and how to proceed, and sets nothing.
                    assert!(message.contains("--isolates"), "{message}");
                    assert!(message.contains("--js-heap-limit <MiB>"), "{message}");
                    assert_eq!(l.heap_limit_bytes, None);
                    continue;
                }
                let heap = l.heap_limit_bytes.unwrap() as u64;
                assert!(heap >= nextrs_runtime::HEAP_BUDGET_MIN);
                // Unless clamped, the pool and its reserve fit the memory.
                let available = limit.map_or(HOST, |m| m * MIB);
                let b = nextrs_runtime::heap_budget(available, isolates, 32 * MIB);
                if expected == "ok" {
                    assert!(b.pool_bytes(heap) <= available, "{limit:?}/{isolates}");
                }
            }
        }

        #[test]
        fn an_explicit_limit_is_the_operators_override() {
            // Applied as given even where auto would refuse; warned about.
            let (result, l) = decide(Some(HeapLimit::Mib(64)), Some(256), 4);
            assert_eq!(result, Ok(Some(HeapWarning::ExplicitExceeds)));
            assert_eq!(l.heap_limit_bytes, Some(64 * 1024 * 1024));
            assert_eq!(l.heap_memory_bytes, None);
            // The warning counts the reserve: 200 MiB heaps in 256 MiB with
            // one isolate do not fit beside 144 MiB of reserve.
            let (result, _) = decide(Some(HeapLimit::Mib(200)), Some(256), 1);
            assert_eq!(result, Ok(Some(HeapWarning::ExplicitExceeds)));
            let (result, _) = decide(Some(HeapLimit::Mib(100)), Some(256), 1);
            assert_eq!(result, Ok(None));
            // Without a container, against the machine's memory.
            let (result, _) = decide(Some(HeapLimit::Mib(8192)), None, 4);
            assert_eq!(result, Ok(Some(HeapWarning::ExplicitExceeds)));
        }

        #[test]
        fn the_default_warns_only_where_v8s_sizing_cannot_fit() {
            // Without a heap setting nothing is configured.
            let (result, l) = decide(None, Some(256), 1);
            assert_eq!(result, Ok(None));
            assert_eq!((l.heap_limit_bytes, l.heap_memory_bytes), (None, None));
            // The check after start, with the limit V8 applied on a 16 GiB
            // machine (1,496 MiB per heap, measured in the RC6-05 matrix).
            let v8 = 1496 * MIB;
            let exceeds = |limit: Option<u64>, isolates| {
                super::super::default_heap_exceeds(
                    limit.map(|m| m * MIB),
                    Some(HOST),
                    isolates,
                    32 * MIB,
                    v8,
                )
            };
            for (limit, isolates) in [(256, 1), (512, 4), (1024, 1), (1024, 2), (2048, 2)] {
                assert!(exceeds(Some(limit), isolates), "{limit}/{isolates}");
            }
            // Room for V8's own heap and the reserve (1,496 + 144 MiB), no
            // container, or a limit above the machine's memory: silent.
            assert!(!exceeds(Some(2048), 1));
            assert!(!exceeds(None, 4));
            assert!(!exceeds(Some(32 * 1024), 4));
        }

        #[test]
        fn the_default_sizes_from_the_container_only_when_there_is_one() {
            // No profile, no flag: the container's limit decides.
            let (result, l) = decide(Some(HeapLimit::Container), Some(512), 2);
            assert_eq!(result, Ok(None));
            assert_eq!(l.heap_limit_bytes, Some(160 * 1024 * 1024));
            // Refused where auto is, and the message names the way back.
            let (result, _) = decide(Some(HeapLimit::Container), Some(256), 4);
            assert!(result.unwrap_err().contains("--profile performance"));
            // No container limit (or one above the machine's memory): V8's
            // own sizing, silently.
            for limit in [None, Some(32 * 1024)] {
                let (result, l) = decide(Some(HeapLimit::Container), limit, 4);
                assert_eq!(result, Ok(None));
                assert_eq!((l.heap_limit_bytes, l.heap_memory_bytes), (None, None));
            }
        }

        #[test]
        fn configured_caches_are_reserved_before_the_heaps() {
            let memory = MemorySettings::profile(Profile::LowMemory);
            assert_eq!(native_cache_bytes(&memory, None, None), 8 * MIB);
            // Prerender bodies are part of the native buffer budget when
            // both are set: the larger one counts.
            assert_eq!(native_cache_bytes(&memory, Some(64), None), 72 * MIB);
            assert_eq!(native_cache_bytes(&memory, Some(64), Some(128)), 136 * MIB);
            // 512 MiB, four isolates: fits (clamped) with the cache, refused once a
            // 256 MiB prerender cache is reserved too.
            let mut limits = Limits {
                isolates: 4,
                ..Limits::default()
            };
            let probe = container(Some(512));
            assert!(apply_heap_limit_with(&mut limits, &memory, 8 * MIB, &probe).is_ok());
            let caches = native_cache_bytes(&memory, Some(256), None);
            assert!(apply_heap_limit_with(&mut limits, &memory, caches, &probe).is_err());
        }
    }

    mod memory_settings {
        use super::super::{Cli, Command, HeapLimit, MemorySettings, Profile};
        use clap::Parser;
        use std::time::Duration;

        fn settings(args: &[&str]) -> Result<MemorySettings, String> {
            let mut argv = vec!["nextrs", "start", "."];
            argv.extend_from_slice(args);
            let cli = Cli::try_parse_from(argv).map_err(|e| e.to_string())?;
            match cli.command {
                Command::Start { limits, .. } => limits.memory(),
                _ => unreachable!("parsed a start command"),
            }
        }

        #[test]
        fn without_a_profile_only_the_heap_sizing_differs() {
            // The default: the heaps follow a container
            // limit; everything else is performance's. Explicit
            // `--profile performance` keeps V8's own sizing.
            let m = settings(&[]).unwrap();
            assert_eq!(m.heap_limit, Some(HeapLimit::Container));
            assert_eq!(
                MemorySettings {
                    heap_limit: None,
                    ..m
                },
                MemorySettings::profile(Profile::Performance)
            );
            let p = settings(&["--profile", "performance"]).unwrap();
            assert_eq!(p.heap_limit, None);
            assert_eq!(
                settings(&["--js-heap-limit", "auto"]).unwrap().heap_limit,
                Some(HeapLimit::Auto)
            );
            assert_eq!(m.compression_cache_mib, 32);
            assert_eq!(m.reclaim_idle, None);
            assert_eq!(m.pressure_percent, None);
            assert_eq!(m.malloc_arena_max, 0);
        }

        #[test]
        fn profiles_set_documented_values() {
            let b = settings(&["--profile", "balanced"]).unwrap();
            assert_eq!(b.heap_limit, Some(HeapLimit::Auto));
            assert_eq!(b.reclaim_idle, Some(Duration::from_secs(30)));
            assert_eq!(b.pressure_percent, Some(90.0));
            let l = settings(&["--profile", "low-memory"]).unwrap();
            assert_eq!(l.compression_cache_mib, 8);
            assert_eq!(l.malloc_arena_max, 0);
            assert_eq!(l.reclaim_idle, Some(Duration::from_secs(10)));
        }

        #[test]
        fn explicit_flags_win_over_the_profile() {
            let m = settings(&[
                "--profile",
                "low-memory",
                "--js-heap-limit",
                "512",
                "--compression-cache",
                "64",
                "--memory-reclaim-idle",
                "0",
                "--memory-pressure-reclaim",
                "0",
                "--malloc-arena-max",
                "0",
            ])
            .unwrap();
            assert_eq!(m.heap_limit, Some(HeapLimit::Mib(512)));
            assert_eq!(m.compression_cache_mib, 64);
            assert_eq!(m.reclaim_idle, None);
            assert_eq!(m.pressure_percent, None);
            assert_eq!(m.malloc_arena_max, 0);
        }

        #[test]
        fn heap_limit_takes_mib_or_auto() {
            assert_eq!(
                settings(&["--js-heap-limit", "auto"]).unwrap().heap_limit,
                Some(HeapLimit::Auto)
            );
            assert_eq!(
                settings(&["--js-heap-limit", "AUTO"]).unwrap().heap_limit,
                Some(HeapLimit::Auto)
            );
            assert!(settings(&["--js-heap-limit", "0"]).is_err());
            assert!(settings(&["--js-heap-limit", "lots"]).is_err());
        }

        #[test]
        fn invalid_reclaim_values_are_refused() {
            assert!(settings(&["--memory-reclaim-idle", "-1"]).is_err());
            assert!(settings(&["--memory-reclaim-idle", "NaN"]).is_err());
            assert!(settings(&["--memory-reclaim-idle", "86401"]).is_err());
            assert!(settings(&["--memory-pressure-reclaim", "150"]).is_err());
            assert!(settings(&["--profile", "turbo"]).is_err());
        }
    }
}
