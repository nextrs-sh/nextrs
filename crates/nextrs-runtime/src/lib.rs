//! Embedded V8 executor for official Next.js route handlers.
//!
//! An [`Executor`] is a pool of one or more V8 isolates. Each isolate runs on
//! its own thread with its own current-thread Tokio runtime, loads Next's
//! adapter bootstrap (`next/dist/build/adapter/setup-node-env.external.js`),
//! and then calls each compiled route's `handler(req, res, ctx)`, the same
//! entry point Next's own server uses. Requests dispatched to one isolate run
//! concurrently in it; request context is kept apart by `AsyncLocalStorage`,
//! implemented on V8's continuation-preserved embedder data.
//!
//! Every isolate is supervised (`pool.rs`): a failed isolate stops receiving
//! work, its in-flight requests fail, and a fresh isolate replaces it with
//! backoff. Admission is bounded (per-isolate concurrency plus a bounded,
//! deadline-limited queue), responses are flow-controlled against a byte
//! budget (`response.rs`), and request bodies are pulled on demand.
//!
//! The JavaScript side gets Web APIs from `deno_web`, Node built-ins from
//! `js/` (NextRS-owned) and `js/node-polyfills.js` (vendored npm packages),
//! and host capabilities only through the ops in `ops.rs`.

mod admission;
mod cache;
mod clock;
mod embedded_js;
mod esm;
mod external;
mod ids;
mod internal;
mod memory;
mod metrics;
mod modules;
mod multipart;
mod net;
mod ops;
mod os_info;
mod pool;
mod response;
mod sandbox;
mod sockets;
mod stdio;
mod tls;
mod web_patches;
mod webcrypto;
mod worker;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;

pub use crate::admission::{
    Accounting as AdmissionAccounting, CgroupProbe, MemoryAdmission, MemoryProbe, MemoryReading,
    MemoryState, ProcessProbe, RequestClass,
};
pub use crate::cache::CacheConfig;
#[doc(hidden)]
pub use crate::clock::CacheClock;
pub use crate::external::{ExternalSnapshot, REFUSABLE_MIN as EXTERNAL_REFUSABLE_MIN};
pub use crate::internal::{
    InternalBody, InternalDispatch, InternalRequest, InternalResponse, InternalUpload,
    MAX_INTERNAL_REQUESTS,
};
pub use crate::memory::{
    CGROUP_EVENTS, CGROUP_STAT_ITEMS, Cgroup, CgroupMemory, CgroupStats, CgroupVersion,
    HEAP_BUDGET_BASE_RESERVE, HEAP_BUDGET_ISOLATE_RESERVE, HEAP_BUDGET_MIN, HeapBudget, LimitKind,
    constrained_memory, heap_budget, physical_memory, release_free_memory, set_malloc_arena_max,
};
pub use crate::metrics::{
    AdmissionSnapshot, CacheSnapshot, ExecutorSnapshot, FetchSnapshot, GC_KINDS, GcPauseSnapshot,
    GcSnapshot, HEAP_SPACES, HeapLimitEpisode, HeapSpaceSnapshot, MallocSnapshot, MemorySnapshot,
    MetricsSnapshot, UpstreamSnapshot, set_malloc_mmap_threshold,
};
pub use crate::modules::{
    CacheHandlerFile, MAX_TRACED_GRANTS, TracedFile, TracedGrants, cache_handler_files,
    traced_file_grants,
};
pub use crate::net::{
    AddrRange, AllowRule, Denied, METADATA_ADDRESSES, NetworkConfig, NetworkLimits, NetworkPolicy,
    Scheme, SocketLimits, Upstream, UpstreamBody, UpstreamBodyStream, UpstreamError,
    UpstreamRequest, UpstreamResponse,
};
pub use crate::pool::{Executor, FailureReason, ReclaimLevel, ReclaimReport};
pub use crate::response::{ResponseEvent, ResponseStream};
pub use crate::sandbox::{FsDenied, FsPolicy};

/// Passes flags to V8 (e.g. `--max-semi-space-size=8`). Process-wide; call
/// before the first [`Executor`] starts. Returns the flags V8 did not
/// recognize. For tuning experiments: some V8 flags weaken the sandbox
/// (`--allow-natives-syntax` exposes engine internals to JavaScript).
///
/// Flags in [`refused_v8_flags`] are never applied; they are returned with
/// the unrecognized ones.
pub fn set_v8_flags(flags: &[String]) -> Vec<String> {
    let refused = refused_v8_flags(flags);
    let mut args = vec!["nextrs".to_owned()];
    args.extend(flags.iter().filter(|f| !refused.contains(f)).cloned());
    let mut rejected: Vec<String> = deno_core::v8_set_flags(args).into_iter().skip(1).collect();
    rejected.extend(refused);
    rejected
}

/// V8 flags NextRS refuses: each makes the string hash seed predictable
/// (a fixed `--hash-seed`, a fixed `--random-seed` or `--predictable` for
/// the generator it is drawn from, or no rehashing of the snapshot's
/// built-in seed), which reopens hash flooding with crafted request data.
///
/// Every spelling V8 accepts is refused, negated ones included: V8 reads
/// `--no-random-seed=7` (or `--norandom_seed=7`) as an illegal value for an
/// integer flag only after it has stored the 7, so the seed is fixed all
/// the same.
pub fn refused_v8_flags(flags: &[String]) -> Vec<String> {
    const REFUSED: [&str; 4] = ["predictable", "random-seed", "hash-seed", "rehash-snapshot"];
    flags
        .iter()
        .filter(|flag| {
            // V8 reads a flag up to a NUL: what follows it would escape the
            // check below.
            if flag.contains('\0') {
                return true;
            }
            let name = flag.trim_start_matches('-').replace('_', "-");
            let name = name.split('=').next().unwrap_or_default();
            let base = name
                .strip_prefix("no-")
                .or_else(|| name.strip_prefix("no"))
                .unwrap_or(name);
            REFUSED.contains(&name) || REFUSED.contains(&base)
        })
        .cloned()
        .collect()
}

/// Whether this build has the test-only `fault-injection` hooks (never in
/// release or dist builds of the CLI; `cargo test --workspace` and
/// `--all-targets` builds unify the feature in). The CLI logs an error at
/// start when it is set.
pub const TEST_HOOKS_COMPILED: bool = cfg!(feature = "fault-injection");

#[cfg(feature = "fault-injection")]
static RAW_OPS_FOR_TESTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Test-only: lets executors whose environment names `NEXTRS_TEST_RAW_OPS`
/// keep the raw op table (tests/permissions.rs). Exists only with the
/// `fault-injection` feature, and nothing outside tests calls it.
#[cfg(feature = "fault-injection")]
#[doc(hidden)]
pub fn allow_raw_ops_for_tests() {
    RAW_OPS_FOR_TESTS.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// How NextRS treats one entry of the operator's `--v8-flags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V8FlagClass {
    /// Heap and garbage-collector sizing and tracing (and `--jitless`):
    /// accepted, with the experimental-flags warning.
    Tuning,
    /// Every other V8 flag. They change how V8 compiles or checks code,
    /// write profiles and logs to files, or are meant for V8's own tests;
    /// some crash the process. Accepted only with `--allow-unsafe-v8-flags`.
    Unsafe,
    /// Never accepted; the text says why.
    Refused(&'static str),
    /// Not a flag (no leading `-`): a value given as a separate word. V8
    /// would read it as the value of the flag before it, so it could set
    /// what the classification of that flag did not see.
    NotAFlag,
}

/// Heap and garbage-collector sizing and tracing flags, the only ones
/// accepted without `--allow-unsafe-v8-flags` (either polarity, any value:
/// V8 itself refuses malformed values).
const TUNING_V8_FLAGS: [&str; 15] = [
    "max-old-space-size",
    "max-semi-space-size",
    "min-semi-space-size",
    "max-heap-size",
    "initial-heap-size",
    "initial-old-space-size",
    "semi-space-growth-factor",
    "optimize-for-size",
    "memory-reducer",
    "single-threaded-gc",
    "trace-gc",
    "trace-gc-verbose",
    "trace-gc-nvp",
    "trace-gc-ignore-scavenger",
    "jitless",
];

/// Refused flags by name (either polarity), with the reason given to the
/// operator. Names ending in `-` are prefixes. Closed under V8's flag
/// implications at the pinned V8 (`scripts/v8-seeded/pin.env`): every flag
/// whose `DEFINE_*IMPLICATION` sets a refused flag, and every
/// `DEFINE_TEST_ONLY_FLAG`, is refused too, so the acknowledgment for other
/// flags cannot switch a refused one on. Recheck on a V8 upgrade.
const REFUSED_V8_FLAGS: [(&str, &str); 27] = [
    ("predictable", HASH_SEED_REASON),
    ("random-seed", HASH_SEED_REASON),
    ("hash-seed", HASH_SEED_REASON),
    ("rehash-snapshot", HASH_SEED_REASON),
    ("allow-natives-syntax", INTRINSICS_REASON),
    ("allow-natives-for-differential-fuzzing", INTRINSICS_REASON),
    ("expose-", INTRINSICS_REASON),
    ("wasm-bounds-checks", MEMORY_SAFETY_REASON),
    ("wasm-stack-checks", MEMORY_SAFETY_REASON),
    ("experimental-wasm-skip-", MEMORY_SAFETY_REASON),
    (
        "experimental-wasm-assume-ref-cast-succeeds",
        MEMORY_SAFETY_REASON,
    ),
    ("experimental-wasm-ref-cast-nop", MEMORY_SAFETY_REASON),
    ("fuzzing", TEST_ONLY_REASON),
    ("sandbox-testing", TEST_ONLY_REASON),
    ("sandbox-fuzzing", TEST_ONLY_REASON),
    ("mock-arraybuffer-allocator", TEST_ONLY_REASON),
    ("abort-on-uncaught-exception", TEST_ONLY_REASON),
    ("test-only-unsafe", TEST_ONLY_REASON),
    ("sandbox-trap-fuzzing", TEST_ONLY_REASON),
    ("run-as-security-poc", TEST_ONLY_REASON),
    ("run-as-sandbox-security-poc", TEST_ONLY_REASON),
    ("disallow-unsafe-flags", TEST_ONLY_REASON),
    ("verify-predictable", HASH_SEED_REASON),
    ("wasm-unsafe-fast-api-wrapper", MEMORY_SAFETY_REASON),
    ("allow-unsafe-function-constructor", INTRINSICS_REASON),
    ("wasm-generate-compilation-hints", TEST_ONLY_REASON),
    ("trace-wasm-generate-compilation-hints", TEST_ONLY_REASON),
];

const HASH_SEED_REASON: &str = "makes V8's string hash seed predictable, which lets crafted \
     request data flood hash tables";
const INTRINSICS_REASON: &str = "exposes engine internals to application code (some of them \
     end the process)";
const MEMORY_SAFETY_REASON: &str = "removes WebAssembly memory-safety checks";
const TEST_ONLY_REASON: &str = "a V8 test configuration: it weakens memory safety or makes \
     application errors end the process";

/// The flag's name with `_` read as `-` (as V8 reads it), and the name
/// without a `no`/`no-` negation.
fn v8_flag_names(flag: &str) -> (String, String) {
    let name = flag.trim_start_matches('-').replace('_', "-");
    let name = name.split('=').next().unwrap_or_default().to_owned();
    let base = name
        .strip_prefix("no-")
        .or_else(|| name.strip_prefix("no"))
        .unwrap_or(&name)
        .to_owned();
    (name, base)
}

/// Classifies one `--v8-flags` entry (see [`V8FlagClass`]).
pub fn classify_v8_flag(flag: &str) -> V8FlagClass {
    // V8 reads a flag up to a NUL: what follows it would escape the checks.
    if flag.contains('\0') {
        return V8FlagClass::Refused("contains a NUL byte");
    }
    if !flag.starts_with('-') || flag.trim_start_matches('-').is_empty() {
        return V8FlagClass::NotAFlag;
    }
    let (name, base) = v8_flag_names(flag);
    let matches = |pattern: &str| {
        [&name, &base]
            .into_iter()
            .any(|n| match pattern.strip_suffix('-') {
                Some(prefix) => n.starts_with(prefix) && n.len() > prefix.len(),
                None => n == pattern,
            })
    };
    if let Some((_, reason)) = REFUSED_V8_FLAGS
        .iter()
        .find(|(pattern, _)| matches(pattern))
    {
        return V8FlagClass::Refused(reason);
    }
    if TUNING_V8_FLAGS.iter().any(|tuning| matches(tuning)) {
        V8FlagClass::Tuning
    } else {
        V8FlagClass::Unsafe
    }
}

/// Checks the operator's `--v8-flags` before any is applied. Refused flags
/// and words that are not flags are errors; flags outside the tuning set
/// are errors unless `allow_unsafe` (`--allow-unsafe-v8-flags`). Returns the
/// accepted flags outside the tuning set, for the caller to log.
pub fn check_v8_flags(flags: &[String], allow_unsafe: bool) -> Result<Vec<String>, String> {
    let mut unsafe_flags = Vec::new();
    for flag in flags {
        match classify_v8_flag(flag) {
            V8FlagClass::Tuning => {}
            V8FlagClass::Unsafe => unsafe_flags.push(flag.clone()),
            V8FlagClass::Refused(reason) => {
                return Err(format!(
                    "V8 flag not allowed: {} ({reason})",
                    flag.replace('\0', "\\0")
                ));
            }
            V8FlagClass::NotAFlag => {
                return Err(format!(
                    "--v8-flags: '{flag}' is not a flag; give values as --flag=value"
                ));
            }
        }
    }
    if !allow_unsafe && !unsafe_flags.is_empty() {
        return Err(format!(
            "V8 flags outside the heap and garbage-collector tuning set need \
             --allow-unsafe-v8-flags: {} (they change how V8 compiles or checks code, \
             can write files, and some end the process; see docs/configuration.md)",
            unsafe_flags.join(" ")
        ));
    }
    Ok(unsafe_flags)
}

/// Gives every isolate its own random string hash seed. V8's embedded
/// snapshot carries the seed it was built with, and V8 keeps it unless
/// `--rehash-snapshot` is set, so without this every NextRS isolate (and
/// every process built from the same V8) hashes strings the same way and
/// colliding input can be computed in advance. `--hash-seed=0` draws the
/// seed from each isolate's random generator. Runs once, after any
/// `--v8-flags` (so these win) and before the first isolate exists (V8
/// freezes its flags when it initializes).
pub(crate) fn randomize_hash_seed() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let args = ["nextrs", "--rehash-snapshot", "--hash-seed=0"].map(str::to_owned);
        let unknown = deno_core::v8_set_flags(args.to_vec());
        debug_assert_eq!(unknown, ["nextrs"], "V8 refused the hash seed flags");
    });
}

/// The Node.js version the runtime reports in `process.version`: the
/// version NextRS is compatibility-tested against, not a claim to be Node.
pub const REPORTED_NODE_VERSION: &str = "22.20.0";

#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    /// The Next.js project directory (contains `node_modules`).
    pub project_dir: PathBuf,
    /// Its build output, normally `<project>/.next`.
    pub dist_dir: PathBuf,
    /// The workspace (monorepo) root the project was built in, when it has
    /// one. Its `node_modules` is readable too: package managers with
    /// workspaces link `<project>/node_modules/<pkg>` to packages installed
    /// there (pnpm always, npm and Yarn when hoisting), and
    /// `output: 'standalone'` reproduces that layout. Nothing else under the
    /// workspace root (sources, `.env*`) becomes readable.
    pub workspace_dir: Option<PathBuf>,
    /// The complete `process.env` seen by JavaScript. Nothing from the host
    /// environment is inherited implicitly.
    pub env: BTreeMap<String, String>,
    /// Module required once before any request: Next's official adapter
    /// bootstrap (`setup-node-env.external.js`) by default.
    pub bootstrap: Option<PathBuf>,
    /// Report every Node built-in module and member JavaScript touches
    /// (once each, as `node-api-access` diagnostics). For compatibility
    /// research; off by default.
    pub trace_node_api: bool,
    pub limits: Limits,
    /// Outbound `fetch`. `None`: JavaScript has no network access, and
    /// `fetch` fails with `ERR_NEXTRS_NET_DENIED`.
    pub network: Option<NetworkConfig>,
    /// The data cache shared by every isolate (fetch cache, unstable_cache),
    /// offered to Next.js as its cache handler. `None`: Next's default
    /// handler, separate in each isolate and in memory only (the build
    /// directory is read-only).
    pub cache: Option<CacheConfig>,
    /// Files under `server/route-cache` that `next build` itself wrote
    /// (absolute paths). Next's cache may seed from them; every other file
    /// there (a server's runtime writes) stays hidden from it.
    pub build_route_cache: Vec<PathBuf>,
    /// `--allow-traced-files`: the single project files the build's output
    /// file traces list, vetted by [`Self::traced_file_grants`], which the
    /// read policy also grants. `None` (the default): none.
    pub traced_files: Option<TracedGrants>,
}

impl ExecutorConfig {
    pub fn new(project_dir: PathBuf, dist_dir: PathBuf) -> Self {
        let mut env = BTreeMap::new();
        env.insert("NODE_ENV".into(), "production".into());
        let bootstrap =
            project_dir.join("node_modules/next/dist/build/adapter/setup-node-env.external.js");
        Self {
            project_dir,
            dist_dir,
            workspace_dir: None,
            env,
            bootstrap: Some(bootstrap),
            trace_node_api: false,
            limits: Limits::default(),
            network: None,
            cache: Some(CacheConfig::default()),
            build_route_cache: Vec::new(),
            traced_files: None,
        }
    }

    /// Read access: the build output and the installed packages (the
    /// project's and, in a monorepo, the workspace root's), and for a
    /// build with custom cache handlers the handler files and the local
    /// modules they require that the build's traces list, inside the
    /// project or workspace root (`modules::handler_read_files`). The rest of
    /// the project and workspace roots (`.env*`, sources, `next.config.*`)
    /// is excluded, except, with [`Self::traced_files`], the single data
    /// files the build's traces list.
    pub fn fs_policy(&self) -> FsPolicy {
        let workspace_packages = self
            .workspace_dir
            .as_ref()
            .map(|root| root.join("node_modules"));
        // A build's custom cache handlers and their own modules (outside
        // the dist directory and node_modules); none without them.
        let handlers = crate::modules::handler_read_files(
            &self.dist_dir,
            &self.grant_roots(),
            &crate::modules::cache_handler_files(&self.dist_dir),
        );
        let traced = self
            .traced_files
            .iter()
            .flat_map(|grants| grants.files.iter())
            .flat_map(|file| [file.path.clone(), file.real.clone()]);
        FsPolicy::new(
            [self.dist_dir.clone(), self.project_dir.join("node_modules")]
                .into_iter()
                .chain(workspace_packages)
                .chain(handlers),
        )
        .with_files(traced)
        .with_project(&self.project_dir, self.traced_files.is_some())
    }

    /// The roots single-file grants may lie in: the project and a plausible
    /// workspace root (`modules::grant_roots`).
    fn grant_roots(&self) -> Vec<PathBuf> {
        crate::modules::grant_roots(&self.project_dir, self.workspace_dir.as_deref())
    }

    /// What `--allow-traced-files` grants and refuses for this build; files
    /// under `excluded` (the cache directories) are refused. Computed once
    /// at startup and stored in [`Self::traced_files`].
    pub fn traced_file_grants(&self, excluded: &[PathBuf]) -> TracedGrants {
        traced_file_grants(&self.dist_dir, &self.grant_roots(), excluded)
    }
}

/// Resource limits of an [`Executor`]. What each one can and cannot
/// guarantee is described on the field; in short, every limit is enforced
/// per request except CPU and heap, which V8 can only enforce per isolate.
#[derive(Debug, Clone)]
pub struct Limits {
    /// V8 isolates (each with its own thread, heap and event loop).
    pub isolates: usize,
    /// Requests executing concurrently inside one isolate.
    pub max_active_per_isolate: usize,
    /// Requests waiting for a slot when every isolate is at its limit.
    /// Beyond this, requests are refused at once ([`RenderError::Overloaded`]).
    pub max_queued: usize,
    /// How long a request may wait for a slot ([`RenderError::QueueTimeout`]).
    pub queue_timeout: Duration,
    /// Deadline from delivery to the isolate until the response has ended
    /// and the request's `waitUntil`/`after()` work has settled. On expiry
    /// the request is cancelled: 504 if no response has started, otherwise
    /// the response is aborted; `req`/`res` emit `close`, and pending
    /// `waitUntil` work is abandoned. It does not stop JavaScript that is
    /// busy on the CPU: that is `stall_timeout`. `None` disables it.
    pub request_timeout: Option<Duration>,
    /// Longest time an isolate's thread may run JavaScript without
    /// returning to its event loop, measured in the thread's **CPU time**
    /// (Linux). Beyond it the **whole isolate** is terminated
    /// (`TerminateExecution`) and replaced: every request in it fails, not
    /// only the one that looped. A turn that is blocked instead of
    /// computing (a slow disk, page faults, CPU throttling) is terminated
    /// only after 6 times this in wall time. Without a per-thread CPU clock,
    /// wall time decides. `None` disables it.
    pub stall_timeout: Option<Duration>,
    /// Longest an isolate may take to start (create the runtime and run
    /// the bootstrap), wall clock. Bootstrap loads Next's server bundles,
    /// which can take seconds of CPU under contention, so it is not judged
    /// by `stall_timeout`. Expiry fails startup (first boot) or counts as
    /// a bootstrap failure (restarts back off). `None` disables it.
    pub bootstrap_timeout: Option<Duration>,
    /// V8 heap limit per isolate. Reaching it terminates and replaces the
    /// isolate instead of aborting the process. `None` keeps V8's default
    /// limit (the near-limit handler is installed either way). With
    /// `heap_memory_bytes` it caps the limit V8 derives from that memory
    /// (never raises it); alone, V8 derives the young generation from the
    /// limit itself.
    pub heap_limit_bytes: Option<usize>,
    /// Size each isolate's heap as V8 would on a machine with this much
    /// memory (V8's `ResourceConstraints::ConfigureDefaults`): the heap
    /// limit, the young generation, the initial limit and the growth
    /// heuristics all follow it. `--js-heap-limit auto` passes the
    /// container's memory divided among the isolates here and a budgeted
    /// limit in `heap_limit_bytes` ([`crate::heap_budget`]). `None` keeps
    /// V8's own defaults, which follow the machine's physical memory and
    /// ignore any container limit. Only the JavaScript heap follows it: it
    /// is not a process memory limit.
    pub heap_memory_bytes: Option<u64>,
    /// Response body bytes buffered per response between JavaScript and
    /// the socket before `res.write()` applies backpressure.
    pub response_buffer_bytes: usize,
    /// Restart backoff after an isolate fails: doubles with each failure
    /// within a minute, up to `restart_backoff_max`.
    pub restart_backoff_initial: Duration,
    pub restart_backoff_max: Duration,
    /// How long an isolate's thread may take to end after its termination
    /// before it is left running and the slot replaced (an isolate blocked
    /// in native code that termination cannot reach). Default 30 s.
    pub wedge_timeout: Duration,
    /// On shutdown, how long in-flight requests may run before their
    /// isolates are terminated.
    pub shutdown_grace: Duration,
    /// Memory-aware admission ([`MemoryAdmission`]): requests are refused
    /// ([`RenderError::MemoryPressure`]) or wait while the container is
    /// near its memory budget. Best effort, on measured memory and
    /// per-request estimates: not a memory limit. `None` (the default):
    /// admission by concurrency only.
    pub memory_admission: Option<MemoryAdmission>,
    /// Limit on ArrayBuffer backing stores V8 allocates for JavaScript
    /// (`new ArrayBuffer`, typed arrays, `Buffer`), over all isolates
    /// together. An allocation of 64 KiB or more that would cross it fails
    /// with a `RangeError` in JavaScript, after V8 has collected garbage and
    /// retried; smaller ones are always granted. Buffers handed to
    /// JavaScript from Rust (request bodies, fetch chunks, file reads) are
    /// not counted. `None` (the default): V8's own allocator, no limit.
    pub external_memory_limit_bytes: Option<usize>,
    /// Experimental (RE-4G): a floor for each isolate's semi-space size.
    /// The young generation (two semi-spaces and the new large-object
    /// space, 3 × the semi-space) is raised to at least 3 × this, rounded
    /// down to a power of two, and the old generation is reduced by the
    /// same amount, so the heap's total stays as configured; the young
    /// generation never takes more than half of it. Applies only with a
    /// configured heap (`heap_limit_bytes` or `heap_memory_bytes`); a
    /// young generation V8 already sized larger is kept. Through V8's
    /// supported `ResourceConstraints`, no V8 flags. `None`: V8's sizing.
    pub young_semi_space_floor_bytes: Option<usize>,
    /// Return the native allocator's free memory to the system
    /// ([`release_free_memory`], glibc's `malloc_trim`) after a failed
    /// isolate's thread has been joined, before the restart backoff. The
    /// exited thread's arena keeps what it freed resident otherwise.
    /// Skipped after a bootstrap failure. Off by default: the CLI turns it
    /// on together with idle or pressure memory reclamation. No effect off
    /// glibc.
    pub trim_after_replacement: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            isolates: 1,
            max_active_per_isolate: 128,
            max_queued: 512,
            queue_timeout: Duration::from_secs(10),
            request_timeout: Some(Duration::from_secs(60)),
            stall_timeout: Some(Duration::from_secs(10)),
            bootstrap_timeout: Some(Duration::from_secs(60)),
            heap_limit_bytes: None,
            heap_memory_bytes: None,
            response_buffer_bytes: 64 * 1024,
            restart_backoff_initial: Duration::from_millis(100),
            restart_backoff_max: Duration::from_secs(30),
            wedge_timeout: Duration::from_secs(30),
            shutdown_grace: Duration::from_secs(10),
            memory_admission: None,
            external_memory_limit_bytes: None,
            young_semi_space_floor_bytes: None,
            trim_after_replacement: false,
        }
    }
}

/// One HTTP request for a route handler.
#[derive(Debug)]
pub struct RenderRequest {
    pub method: String,
    /// Path and query, as received.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: RequestBody,
    /// Absolute path of the compiled route entry (`.next/server/app/**/page.js`).
    pub entry: PathBuf,
    pub remote_address: Option<String>,
    /// Headers the serving layer puts on the response before the handler
    /// runs (next start's base server does this for `Vary`). The handler
    /// may override them.
    pub initial_headers: Vec<(String, String)>,
    /// The status the response starts with (next start sets 404 before it
    /// renders the not-found page). `None` is 200. The handler may change it.
    pub initial_status: Option<u16>,
    /// What JavaScript calls for the request.
    pub invocation: Invocation,
    /// The absolute URL next start records as the request's `initURL`
    /// (`<protocol>://<hostname>:<port><url>`, next-server's
    /// attachRequestMeta). Next builds the `NextRequest` URL of a route
    /// handler from it; without it the URL has no host or port.
    pub init_url: Option<String>,
}

/// How a request reaches Next's compiled code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Invocation {
    /// The entry's `handler(req, res, ctx)`, which routes the URL itself.
    #[default]
    Handler,
    /// The entry's `handler` with the request meta next start's base
    /// server adds after routing (see [`RouteMeta`]).
    Routed(RouteMeta),
    /// The compiled proxy (`entry` is `server/middleware.js`): its default
    /// export, called as next start's `runMiddleware` calls it. The
    /// response is the proxy's `NextResponse` (status, headers, body), for
    /// the serving layer to apply.
    Proxy {
        /// The absolute URL the proxy's `NextRequest` gets
        /// (`http://localhost:<port><pathname><query>`, as next start).
        url: String,
    },
}

/// Request meta for a routed request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteMeta {
    /// Cookies the proxy set (`middlewareCookie`): Next merges them into
    /// any `Set-Cookie` the route writes.
    pub middleware_cookies: Vec<String>,
    /// Set when the request was rewritten to this route.
    pub rewrite: Option<Rewrite>,
    /// With Next's i18n config: the locale meta routing found.
    pub locale: Option<LocaleMeta>,
    /// A dynamic route requested by its own template path
    /// (`/blog/%5Bslug%5D`): the route's page and the pathname (without
    /// basePath or locale) its params come from. next start passes a dynamic
    /// route its params from the path; without them Next's handler takes a
    /// param left as its placeholder from a same-named query parameter.
    pub template: Option<TemplateParams>,
}

/// See [`RouteMeta::template`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateParams {
    /// The route's page, e.g. `/blog/[slug]`.
    pub page: String,
    /// The requested pathname, without basePath or locale.
    pub pathname: String,
}

/// next start's locale request meta (`locale`, `defaultLocale`,
/// `isLocaleDomain`), which Next's page handlers read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleMeta {
    pub locale: String,
    pub default_locale: String,
    pub locale_domain: bool,
}

/// A rewrite's target, for the params and query the route renders with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewrite {
    /// The route's page, e.g. `/blog/[slug]`.
    pub page: String,
    /// The rewritten pathname (without basePath) the params come from.
    pub pathname: String,
    /// The routed query, as a JSON object (values strings or arrays).
    pub query_json: String,
}

/// A request body stream. JavaScript pulls one item per `_read()`, so the
/// producer (the HTTP connection) only reads as fast as the handler
/// consumes. Size limits are the producer's job: it should yield
/// [`BodyError::TooLarge`] once the limit is crossed.
pub type BodyStream = Pin<Box<dyn futures_util::Stream<Item = Result<Bytes, BodyError>> + Send>>;

pub enum RequestBody {
    Empty,
    Full(Bytes),
    Stream(BodyStream),
}

impl fmt::Debug for RequestBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("Empty"),
            Self::Full(bytes) => write!(f, "Full({} bytes)", bytes.len()),
            Self::Stream(_) => f.write_str("Stream"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyError {
    /// The body exceeded the configured limit.
    TooLarge { limit: u64 },
    /// The connection failed or the client aborted the upload.
    Aborted(String),
}

impl fmt::Display for BodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { limit } => write!(f, "request body exceeds the {limit}-byte limit"),
            Self::Aborted(reason) => write!(f, "request body aborted: {reason}"),
        }
    }
}

#[derive(Debug)]
pub enum ExecutorError {
    /// Bootstrapping JavaScript failed (with the JS error and stack).
    Bootstrap(String),
    /// The executor has stopped.
    Stopped,
    Io(std::io::Error),
}

impl fmt::Display for ExecutorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bootstrap(error) => write!(f, "JavaScript bootstrap failed: {error}"),
            Self::Stopped => f.write_str("the JavaScript executor has stopped"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ExecutorError {}

/// Why a request was not handed to an isolate. JavaScript never saw it, so
/// a client may retry it whatever its method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderError {
    /// Every isolate is at its concurrency limit and the queue is full.
    Overloaded,
    /// The request waited `queue_timeout` without getting a slot.
    QueueTimeout,
    /// The executor is shutting down.
    ShuttingDown,
    /// The chosen isolate failed before the request could be delivered.
    Unavailable,
    /// Memory-aware admission: the container is at its critical memory
    /// level while other requests run.
    MemoryPressure,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Overloaded => "every JavaScript isolate is busy and the queue is full",
            Self::QueueTimeout => "timed out waiting for a JavaScript isolate",
            Self::ShuttingDown => "the JavaScript executor is shutting down",
            Self::Unavailable => "the JavaScript isolate became unavailable",
            Self::MemoryPressure => "the server is near its memory limit",
        })
    }
}

impl std::error::Error for RenderError {}

impl RenderError {
    /// Stable machine-readable name (used in `x-nextrs-error`).
    pub fn code(self) -> &'static str {
        match self {
            Self::Overloaded => "executor-overloaded",
            Self::QueueTimeout => "executor-queue-timeout",
            Self::ShuttingDown => "executor-shutting-down",
            Self::Unavailable => "executor-unavailable",
            Self::MemoryPressure => "executor-memory-pressure",
        }
    }

    /// Seconds a client should wait before retrying (`Retry-After`).
    /// Longer under memory pressure: the state needs its cooldown (1 s)
    /// and a fresh reading to clear.
    pub fn retry_after_secs(self) -> u64 {
        match self {
            Self::MemoryPressure => 2,
            _ => 1,
        }
    }
}

#[cfg(test)]
mod v8_flag_tests {
    use super::{V8FlagClass, check_v8_flags, classify_v8_flag, refused_v8_flags};

    fn owned(flags: &[&str]) -> Vec<String> {
        flags.iter().map(|f| (*f).to_owned()).collect()
    }

    #[test]
    fn flags_that_make_the_hash_seed_predictable_are_refused() {
        let flags = owned(&[
            "--predictable",
            "--random-seed=42",
            "--random_seed=1",
            "--hash-seed=7",
            "--hash_seed",
            "--no-rehash-snapshot",
            "--no_rehash_snapshot",
            "--rehash-snapshot=false",
            "--norehash-snapshot",
            "--norehash_snapshot",
            "-hash-seed=7",
            // Negated spellings still store an integer value in V8.
            "--no-random-seed=7",
            "--norandom_seed=7",
            "--no-random-seed",
            "--no_hash_seed=3",
            "--nohash-seed=3",
            "--no-predictable",
            "--max-old-space-size=64\0--random-seed=7",
        ]);
        assert_eq!(refused_v8_flags(&flags), flags);
    }

    #[test]
    fn other_flags_are_not_refused() {
        let flags = owned(&[
            "--max-old-space-size=64",
            "--predictable-gc-schedule",
            "--expose-gc",
            "--no-opt",
            "--stack-size=900",
            "--nopredictable-gc-schedule",
            "--no-expose-gc",
        ]);
        assert!(refused_v8_flags(&flags).is_empty());
    }

    #[test]
    fn tuning_flags_are_accepted_in_either_polarity() {
        for flag in [
            "--max-old-space-size=64",
            "--max-semi-space-size=8",
            "--min_semi_space_size=8",
            "--optimize-for-size",
            "--no-memory-reducer",
            "--nomemory_reducer",
            "--trace-gc",
            "--trace-gc-nvp",
            "--single-threaded-gc",
            "--jitless",
            "-max-old-space-size=64",
        ] {
            assert_eq!(classify_v8_flag(flag), V8FlagClass::Tuning, "{flag}");
        }
    }

    #[test]
    fn flags_that_expose_internals_or_remove_checks_are_refused() {
        for flag in [
            "--allow-natives-syntax",
            "--allow_natives_syntax",
            "--noallow-natives-syntax",
            "--allow-natives-for-differential-fuzzing",
            "--expose-gc",
            "--expose_gc_as=collect",
            "--expose-trigger-failure",
            "--expose-externalize-string",
            "--expose-memory-corruption-api",
            "--no-expose-wasm",
            "--no-wasm-bounds-checks",
            "--nowasm_bounds_checks",
            "--no-wasm-stack-checks",
            "--experimental-wasm-skip-bounds-checks",
            "--experimental-wasm-skip-null-checks",
            "--fuzzing",
            "--sandbox-testing",
            "--abort-on-uncaught-exception",
            "--mock-arraybuffer-allocator",
            "--hash-seed=7",
            "--no-random-seed=7",
            "--max-old-space-size=64\0--allow-natives-syntax",
            // Flags that imply a refused one (V8 DEFINE_IMPLICATION).
            "--run-as-security-poc",
            "--run-as-sandbox-security-poc",
            "--disallow-unsafe-flags",
            "--sandbox-trap-fuzzing",
            "--verify-predictable",
            "--test-only-unsafe",
            "--wasm-unsafe-fast-api-wrapper",
            "--allow-unsafe-function-constructor",
            "--wasm-generate-compilation-hints",
        ] {
            assert!(
                matches!(classify_v8_flag(flag), V8FlagClass::Refused(_)),
                "{flag}: {:?}",
                classify_v8_flag(flag)
            );
        }
        // Refused even with the acknowledgment.
        let error = check_v8_flags(&["--expose-gc".to_owned()], true).unwrap_err();
        assert!(error.contains("--expose-gc"), "{error}");
    }

    #[test]
    fn other_flags_need_the_acknowledgment() {
        let flags: Vec<String> = [
            "--perf-basic-prof",
            "--logfile=/dev/null",
            "--no-opt",
            "--stack-size=900",
            "--predictable-gc-schedule",
            "--max-semi-space-size=8",
        ]
        .map(str::to_owned)
        .to_vec();
        for flag in &flags[..5] {
            assert_eq!(classify_v8_flag(flag), V8FlagClass::Unsafe, "{flag}");
        }
        let error = check_v8_flags(&flags, false).unwrap_err();
        assert!(error.contains("--allow-unsafe-v8-flags"), "{error}");
        assert!(error.contains("--perf-basic-prof"), "{error}");
        assert!(!error.contains("--max-semi-space-size"), "{error}");
        assert_eq!(check_v8_flags(&flags, true).unwrap(), flags[..5].to_vec());
        assert_eq!(
            check_v8_flags(&["--max-semi-space-size=8".to_owned()], false).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn values_must_be_attached_to_their_flag() {
        // V8 would read the separate word as the value of the flag before
        // it, unseen by the classification of that flag.
        for word in ["8", "--", "-", "allow-natives-syntax"] {
            assert_eq!(classify_v8_flag(word), V8FlagClass::NotAFlag, "{word}");
        }
        let error = check_v8_flags(&["--max-semi-space-size".to_owned(), "8".to_owned()], true)
            .unwrap_err();
        assert!(error.contains("--flag=value"), "{error}");
    }
}
