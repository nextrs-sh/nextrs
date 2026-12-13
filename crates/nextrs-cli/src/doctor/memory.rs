//! Memory: the container limit `nextrs start` would see, the V8 heap sizing
//! it would apply (its own function, [`crate::apply_heap_limit_with`]), and
//! what the configured memory budgets add up to beside that limit.
//!
//! Nothing is started: the cgroup files are read as `nextrs start` reads
//! them, and no isolate is created, so V8's own heap limit (used when no
//! heap limit applies) is not known here. A sum of budgets that fits is
//! reported as information, never as a pass: the budgets bound what NextRS
//! holds in its caches and heaps, not the process.

use nextrs_adapter::BuildInfo;
use nextrs_runtime::{CgroupMemory, LimitKind};

use super::DoctorArgs;
use super::report::{Category, Finding, Level};
use crate::{HeapLimit, HeapWarning, JsRuntime, MemoryProbe};

const MIB: u64 = 1024 * 1024;
const DOCS_MEMORY: &str =
    "https://github.com/nextrs-sh/nextrs/blob/main/docs/configuration.md#memory";

/// Where the container limit came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    /// `--container-memory`.
    Flag,
    /// The memory cgroup Doctor runs in.
    Cgroup,
}

/// The memory figures `nextrs start` would read.
#[derive(Debug, Clone, Copy)]
pub struct Probe {
    /// A container limit below the machine's memory (as `nextrs start`
    /// treats one), with its source.
    pub container: Option<(u64, LimitSource)>,
    /// The machine's memory, where Doctor runs. Unknown with
    /// `--container-memory` (the container may run elsewhere).
    pub physical: Option<u64>,
}

impl Probe {
    pub fn detect(args: &DoctorArgs) -> Self {
        if let Some(mib) = args.runtime.container_memory {
            return Self {
                container: Some((mib.saturating_mul(MIB), LimitSource::Flag)),
                physical: None,
            };
        }
        let physical = nextrs_runtime::physical_memory();
        let limit = CgroupMemory::current()
            .and_then(|m| m.limit)
            .filter(|l| physical.is_none_or(|p| *l < p));
        Self {
            container: limit.map(|l| (l, LimitSource::Cgroup)),
            physical,
        }
    }

    fn limit(&self) -> Option<u64> {
        self.container.map(|(l, _)| l)
    }

    /// The probe [`crate::apply_heap_limit_with`] takes.
    fn start_probe(&self) -> MemoryProbe {
        MemoryProbe {
            cgroup_memory: self.limit().map(|limit| CgroupMemory {
                limit: Some(limit),
                limit_kind: Some(LimitKind::Max),
                usage: 0,
                inactive_file: 0,
            }),
            cgroup_dir: None,
            physical: self.physical,
        }
    }
}

fn mib(bytes: u64) -> u64 {
    bytes / MIB
}

/// One budget in the sum: a name, its bytes, and whether the V8 heap
/// budget reserves room for it.
struct Part {
    name: &'static str,
    bytes: u64,
}

pub fn findings(args: &DoctorArgs, info: Option<&BuildInfo>, probe: &Probe) -> Vec<Finding> {
    let r = Category::RuntimeConfig;
    let mut out = Vec::new();
    // Isolates run with --js-runtime embedded-v8; without the flag, Doctor
    // assumes it when the build needs JavaScript (or no build was read).
    let executor = match args.runtime.js_runtime {
        Some(JsRuntime::EmbeddedV8) => true,
        Some(JsRuntime::None) => false,
        None => info.is_none_or(super::needs_javascript),
    };

    // The limit itself.
    out.push(match probe.container {
        Some((limit, LimitSource::Flag)) => Finding::new(
            "NEXTRS-DOC-416",
            Level::Info,
            r,
            format!("Container memory limit: {} MiB (--container-memory)", mib(limit)),
            "Doctor evaluates the memory sizing nextrs start would apply under this limit. \
             nextrs start itself reads the limit of the cgroup it runs in.",
        ),
        Some((limit, LimitSource::Cgroup)) => Finding::new(
            "NEXTRS-DOC-416",
            Level::Info,
            r,
            format!("Container memory limit: {} MiB", mib(limit)),
            "Read from the memory cgroup Doctor runs in, as nextrs start reads it. If nextrs \
             start runs in another container, pass its limit with --container-memory <MiB>.",
        ),
        None => Finding::new(
            "NEXTRS-DOC-416",
            Level::Info,
            r,
            "No container memory limit detected",
            match probe.physical {
                Some(p) => format!(
                    "Doctor runs without a memory limit below the machine's memory ({} MiB). If \
                     nextrs start will run in a container with a memory limit, pass it with \
                     --container-memory <MiB>.",
                    mib(p)
                ),
                None => "Doctor could read neither a container limit nor the machine's memory. \
                         Pass the deployment's limit with --container-memory <MiB>."
                    .to_owned(),
            },
        ),
    }
    .component("--container-memory")
    .docs(DOCS_MEMORY));

    // The memory flags, checked as nextrs start checks them.
    let memory = match args.limits.memory() {
        Ok(memory) => memory,
        Err(error) => {
            out.push(invalid(&error));
            return out;
        }
    };
    if let Err(error) = args.resources.validate() {
        out.push(invalid(&error));
        return out;
    }
    let native_caches = crate::native_cache_bytes(
        &memory,
        args.limits.prerender_cache,
        args.resources.native_buffer_budget,
    );
    let mut limits = args.limits.executor_limits();
    let isolates = limits.isolates.max(1);
    let available = match (probe.limit(), probe.physical) {
        (Some(l), Some(p)) => Some(l.min(p)),
        (l, p) => l.or(p),
    };
    let budget = available.map(|a| nextrs_runtime::heap_budget(a, isolates, native_caches));

    // V8 heaps: the decision nextrs start makes, by its own function.
    let mut heap_known = false;
    if executor {
        let decision =
            crate::apply_heap_limit_with(&mut limits, &memory, native_caches, &probe.start_probe());
        if let Err(error) = args.resources.apply(&mut limits) {
            out.push(invalid(&error));
            return out;
        }
        heap_known = limits.heap_limit_bytes.is_some();
        out.push(heap_finding(
            &decision, &memory, &limits, budget, probe, isolates,
        ));
    }

    // What the configured budgets add up to.
    let mut parts: Vec<Part> = Vec::new();
    let mut unbounded: Vec<&str> = Vec::new();
    if executor {
        if let Some(heap) = limits.heap_limit_bytes {
            let heap = u64::try_from(heap).unwrap_or(u64::MAX);
            parts.push(Part {
                name: "V8 heap limits",
                bytes: heap.saturating_mul(u64::try_from(isolates).unwrap_or(u64::MAX)),
            });
        }
        parts.push(Part {
            name: "NextRS's native reserve (an estimate: binary, server, per-isolate native memory)",
            bytes: nextrs_runtime::HEAP_BUDGET_BASE_RESERVE.saturating_add(
                nextrs_runtime::HEAP_BUDGET_ISOLATE_RESERVE
                    .saturating_mul(u64::try_from(isolates).unwrap_or(u64::MAX)),
            ),
        });
        if !args.cache.no_shared_cache {
            parts.push(Part {
                name: "data cache (--cache-max-memory)",
                bytes: args.cache.cache_max_memory.max(1).saturating_mul(MIB),
            });
        }
        match limits.external_memory_limit_bytes {
            Some(bytes) => parts.push(Part {
                name: "ArrayBuffers (--js-external-memory-limit)",
                bytes: u64::try_from(bytes).unwrap_or(u64::MAX),
            }),
            None => unbounded.push("ArrayBuffer memory (no --js-external-memory-limit)"),
        }
        unbounded.push("fetch and socket buffers");
    }
    parts.push(Part {
        name: "compression cache (--compression-cache)",
        bytes: u64::try_from(memory.compression_cache_mib)
            .unwrap_or(u64::MAX)
            .saturating_mul(MIB),
    });
    let buffers = args
        .limits
        .prerender_cache
        .unwrap_or(0)
        .max(args.resources.native_buffer_budget.unwrap_or(0));
    if buffers > 0 {
        parts.push(Part {
            name: "prerender cache and native buffer budget",
            bytes: buffers.saturating_mul(MIB),
        });
    } else if args.limits.prerender_cache.is_none() {
        unbounded.push("prerendered pages read into memory at start (no --prerender-cache)");
    }
    let images = info
        .and_then(|i| i.images.as_ref())
        .is_some_and(|i| !i.disabled());
    if images {
        let b = crate::image_budgets(
            args.images.image_memory_budget,
            args.images.image_source_budget,
            args.images.image_cache_max_memory,
            probe.limit(),
            probe.physical,
            &nextrs_server::ImageOptions::default(),
        );
        parts.push(Part {
            name: "image transformations (--image-memory-budget)",
            bytes: b.memory,
        });
        parts.push(Part {
            name: "image sources (--image-source-budget)",
            bytes: b.source,
        });
        parts.push(Part {
            name: "optimized images in memory (--image-cache-max-memory)",
            bytes: b.cache,
        });
    }
    unbounded.push("the native allocator's retained memory");
    let total: u64 = parts.iter().map(|p| p.bytes).sum();
    let mut sorted: Vec<&Part> = parts.iter().filter(|p| p.bytes > 0).collect();
    sorted.sort_by_key(|p| std::cmp::Reverse(p.bytes));
    let listed = sorted
        .iter()
        .map(|p| format!("{} {} MiB", p.name, mib(p.bytes)))
        .collect::<Vec<_>>()
        .join(", ");
    let heaps_note = if executor && !heap_known {
        " V8's own heap limits are not included: they are known only once the isolates run."
    } else {
        ""
    };
    let not_bounded = format!(
        "Not bounded by any of these: {}. NextRS does not enforce a process memory limit; a \
         container's limit is enforced by the kernel, by killing the process.",
        unbounded.join(", ")
    );
    out.push(match probe.limit() {
        Some(limit) if total > limit => Finding::new(
            "NEXTRS-DOC-417",
            Level::Warning,
            r,
            format!(
                "Configured memory budgets add up to {} MiB, above the {} MiB limit",
                mib(total),
                mib(limit)
            ),
            format!(
                "Each budget is enforced on its own, but together they allow more than the \
                 container's memory: {listed}.{heaps_note} Under load that fills several of \
                 them at once, the kernel can kill the whole process. {not_bounded}"
            ),
        )
        .component("--container-memory")
        .suggest(
            "Lower the largest budgets (image budgets, --cache-max-memory, \
             --compression-cache, --prerender-cache), use fewer --isolates, or give the \
             container more memory.",
        )
        .docs(DOCS_MEMORY),
        Some(limit) => Finding::new(
            "NEXTRS-DOC-417",
            Level::Info,
            r,
            format!(
                "Configured memory budgets add up to {} of {} MiB",
                mib(total),
                mib(limit)
            ),
            format!(
                "{listed}.{heaps_note} This sums NextRS's bounded budgets and its reserve \
                 estimate; it does not show that the application fits. {not_bounded}"
            ),
        )
        .docs(DOCS_MEMORY),
        None => Finding::new(
            "NEXTRS-DOC-417",
            Level::Info,
            r,
            format!(
                "Configured memory budgets add up to {} MiB (no limit to compare with)",
                mib(total)
            ),
            format!("{listed}.{heaps_note} {not_bounded}"),
        )
        .docs(DOCS_MEMORY),
    });
    out
}

fn invalid(error: &str) -> Finding {
    Finding::new(
        "NEXTRS-DOC-416",
        Level::Error,
        Category::RuntimeConfig,
        "Memory or resource flags are invalid",
        format!("nextrs start refuses them: {error}"),
    )
    .docs(DOCS_MEMORY)
}

fn heap_finding(
    decision: &Result<Option<HeapWarning>, String>,
    memory: &crate::MemorySettings,
    limits: &nextrs_runtime::Limits,
    budget: Option<nextrs_runtime::HeapBudget>,
    probe: &Probe,
    isolates: usize,
) -> Finding {
    let r = Category::RuntimeConfig;
    let heap_mib = limits.heap_limit_bytes.map(|b| b as u64 / MIB);
    let reserved = budget.map_or(0, |b| mib(b.reserved));
    let origin = match memory.heap_limit {
        Some(HeapLimit::Container) => "the default without --profile",
        Some(HeapLimit::Auto) => "--js-heap-limit auto (or --profile balanced / low-memory)",
        Some(HeapLimit::Mib(_)) => "--js-heap-limit",
        None => "--profile performance",
    };
    match decision {
        Err(error) => Finding::new(
            "NEXTRS-DOC-416",
            Level::Error,
            r,
            "nextrs start refuses this memory configuration",
            error.clone(),
        )
        .component("--js-heap-limit")
        .suggest("Use fewer --isolates, smaller native caches or more memory.")
        .docs(DOCS_MEMORY),
        Ok(Some(HeapWarning::Clamped)) => Finding::new(
            "NEXTRS-DOC-416",
            Level::Warning,
            r,
            format!("Each of {isolates} isolates gets only the minimum heap"),
            format!(
                "After NextRS's native reserve ({reserved} MiB), the memory left is too small \
                 for {isolates} isolates; each gets the minimum heap limit ({} MiB), and the \
                 process may not fit the container under load ({origin}).",
                heap_mib.unwrap_or_default()
            ),
        )
        .component("--isolates")
        .suggest("Use fewer --isolates or give the container more memory.")
        .docs(DOCS_MEMORY),
        Ok(Some(HeapWarning::ExplicitExceeds)) => Finding::new(
            "NEXTRS-DOC-416",
            Level::Warning,
            r,
            "--js-heap-limit may not fit the memory available",
            format!(
                "{isolates} isolate(s) × {} MiB of heap, with NextRS's native reserve \
                 ({reserved} MiB), may grow past {} MiB; a container's limit is enforced by \
                 killing the process. An explicit --js-heap-limit is applied as given.",
                heap_mib.unwrap_or_default(),
                budget.map_or(0, |b| mib(b.available))
            ),
        )
        .component("--js-heap-limit")
        .suggest("Use --js-heap-limit auto, fewer --isolates, or more memory.")
        .docs(DOCS_MEMORY),
        Ok(Some(HeapWarning::NoMemoryFigure)) => Finding::new(
            "NEXTRS-DOC-416",
            Level::Unknown,
            r,
            "Heap sizing cannot be evaluated",
            "--js-heap-limit auto needs a container limit or the machine's memory, and Doctor \
             could read neither; nextrs start then keeps V8's own heap sizing.",
        )
        .component("--container-memory")
        .suggest("Pass the deployment's limit with --container-memory <MiB>.")
        .docs(DOCS_MEMORY),
        Ok(None) => match (heap_mib, limits.heap_memory_bytes) {
            (Some(heap), Some(_)) => Finding::new(
                "NEXTRS-DOC-416",
                Level::Info,
                r,
                format!("V8 heaps sized from the available memory: {isolates} × {heap} MiB"),
                format!(
                    "Of {} MiB ({origin}), {reserved} MiB is reserved for NextRS's native \
                     memory and caches and the rest is divided over {isolates} isolate(s). \
                     Reaching a heap limit replaces that isolate. Heap limits bound the \
                     JavaScript heaps only, not the process.",
                    budget.map_or(0, |b| mib(b.available))
                ),
            )
            .component("--js-heap-limit")
            .docs(DOCS_MEMORY),
            (Some(heap), None) => Finding::new(
                "NEXTRS-DOC-416",
                Level::Info,
                r,
                format!("Explicit heap limit: {isolates} × {heap} MiB"),
                "--js-heap-limit is applied as given (the operator's override). Heap limits \
                 bound the JavaScript heaps only, not the process.",
            )
            .component("--js-heap-limit")
            .docs(DOCS_MEMORY),
            _ if probe.limit().is_some() => Finding::new(
                "NEXTRS-DOC-416",
                Level::Warning,
                r,
                "V8 sizes the heaps from the machine's memory, not the container's limit",
                format!(
                    "With {origin}, each isolate's heap limit comes from the machine's memory. \
                     Heap growth can then pass the container's limit and end in an \
                     out-of-memory kill of the whole process instead of an isolate \
                     replacement. nextrs start warns about it once the isolates run."
                ),
            )
            .component("--profile")
            .suggest(
                "Drop --profile performance, or use --js-heap-limit auto (or --profile balanced \
                 or low-memory) to size the heaps from the container.",
            )
            .docs(DOCS_MEMORY),
            _ => Finding::new(
                "NEXTRS-DOC-416",
                Level::Info,
                r,
                "V8 sizes the heaps from the machine's memory",
                "No container memory limit applies, so each isolate's heap limit is V8's own, \
                 from the machine's memory.",
            )
            .component("--js-heap-limit")
            .docs(DOCS_MEMORY),
        },
    }
}
