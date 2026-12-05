//! The clock the shared cache and Next.js judge cache freshness on.
//!
//! Next.js stamps and judges its cache on `performance.timeOrigin +
//! performance.now()` (tags-manifest.external.js `areTagsExpired`, the
//! incremental cache's age and `revalidateAfter`, the `"use cache"`
//! handler, `revalidateTag`'s `revalidatedAt`): a clock that follows the
//! monotonic clock once the process has started. The shared store stamps
//! entries and tag revalidations for every isolate, so it must use that
//! same clock, and every isolate must share one: if the store read the
//! wall clock, or each isolate took its own origin from the wall clock at
//! its boot, a wall-clock step after boot (an NTP step, `date -s`, a VM
//! restored from a snapshot) would set them apart by the size of the step.
//! A step forward then served a revalidated entry once more; a step back
//! kept `revalidateTag` from expiring entries written before it, and made
//! a time-based ISR page look stale on every request (issue #58).
//!
//! [`CacheClock`] is that clock: anchored to the wall clock once, then
//! advanced by the monotonic clock only. Each isolate's
//! `performance.timeOrigin` is derived from it (`ops.rs`), so
//! `performance.timeOrigin + performance.now()` in any isolate, including
//! one started after a step, reads what the store reads. `Date.now()` is
//! not touched: it keeps following the wall clock.
//!
//! Across processes the clock is the wall clock again: a new process
//! anchors to it when it starts, as a persisted cache's stamps were made
//! on its predecessor's clock (`--cache-dir`). What happened to the wall
//! clock while no process ran, or during a previous process's life, is
//! not corrected for.

use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Unix time on one monotonic clock: the wall-clock time `origin` read at
/// `anchor`, advanced since by the monotonic clock only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheClock {
    /// Unix time at `anchor`.
    origin: Duration,
    anchor: Instant,
}

impl CacheClock {
    /// The process's clock, anchored to the wall clock when first used
    /// (the executor's start).
    pub fn process() -> Self {
        static PROCESS: OnceLock<CacheClock> = OnceLock::new();
        *PROCESS.get_or_init(Self::anchored_now)
    }

    /// A clock anchored to the wall clock now.
    fn anchored_now() -> Self {
        let anchor = Instant::now();
        let origin = origin_of_monotonic(
            || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
            },
            || anchor.elapsed(),
        );
        Self { origin, anchor }
    }

    /// For tests: this clock as it reads after the wall clock moved by
    /// `ms` (negative: back) since it was anchored. The clock itself does
    /// not follow such a step; `Date.now()` does, so a test pairs a
    /// clock shifted by `-ms` with the real wall clock to reproduce what a
    /// step of `ms` does to a running process.
    #[doc(hidden)]
    pub fn shifted_ms(self, ms: i64) -> Self {
        let by = Duration::from_millis(ms.unsigned_abs());
        Self {
            origin: if ms >= 0 {
                self.origin + by
            } else {
                self.origin.saturating_sub(by)
            },
            anchor: self.anchor,
        }
    }

    /// This clock, or, if it reads earlier than `ms` (Unix milliseconds)
    /// now, the same clock moved forward to read `ms` now: a persisted
    /// cache's timeline continued (cache.rs).
    pub(crate) fn not_before_ms(self, ms: u64) -> Self {
        let now = self.now_ms();
        if now >= ms {
            self
        } else {
            self.shifted_ms((ms - now) as i64)
        }
    }

    /// Now, as Unix time.
    pub fn now(&self) -> Duration {
        self.at(Instant::now())
    }

    /// Now, in Unix milliseconds.
    pub fn now_ms(&self) -> u64 {
        self.now().as_millis() as u64
    }

    /// The time `instant` was, on this clock (Unix time). For an isolate's
    /// start instant this is its `performance.timeOrigin`.
    pub fn at(&self, instant: Instant) -> Duration {
        match instant.checked_duration_since(self.anchor) {
            Some(after) => self.origin + after,
            None => self
                .origin
                .saturating_sub(self.anchor.duration_since(instant)),
        }
    }
}

/// A bracket at most this wide puts the origin within half of it.
const ORIGIN_BRACKET: Duration = Duration::from_micros(20);
const ORIGIN_ATTEMPTS: usize = 16;

/// The wall-clock time (since the Unix epoch) at which `mono` read zero.
///
/// Reading the wall clock, then the monotonic clock, and subtracting
/// makes the origin early by any delay between the two reads (the thread
/// preempted under CPU contention): RE-4.1 measured up to 23 ms. Here each
/// wall reading is taken between two monotonic readings and the narrowest
/// of a few such brackets is used, at its midpoint.
pub(crate) fn origin_of_monotonic(
    mut wall: impl FnMut() -> Duration,
    mut mono: impl FnMut() -> Duration,
) -> Duration {
    // (bracket width, origin)
    let mut best: Option<(Duration, Duration)> = None;
    for _ in 0..ORIGIN_ATTEMPTS {
        let before = mono();
        let now = wall();
        let after = mono();
        let width = after.saturating_sub(before);
        let origin = now.saturating_sub(before + width / 2);
        if best.is_none_or(|(narrowest, _)| width < narrowest) {
            best = Some((width, origin));
        }
        if width <= ORIGIN_BRACKET {
            break;
        }
    }
    best.map_or(Duration::ZERO, |(_, origin)| origin)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    /// A clock whose anchor is `anchor` and whose origin is `origin`, for
    /// tests that need exact values.
    fn clock(origin: Duration, anchor: Instant) -> CacheClock {
        CacheClock { origin, anchor }
    }

    #[test]
    fn the_clock_advances_with_the_monotonic_clock_only() {
        let anchor = Instant::now();
        let origin = Duration::from_secs(1_800_000_000);
        let c = clock(origin, anchor);
        assert_eq!(c.at(anchor), origin);
        assert_eq!(
            c.at(anchor + Duration::from_millis(1500)),
            origin + Duration::from_millis(1500)
        );
    }

    #[test]
    fn an_instant_before_the_anchor_maps_before_the_origin() {
        let anchor = Instant::now() + Duration::from_secs(5);
        let origin = Duration::from_secs(1_800_000_000);
        let c = clock(origin, anchor);
        assert_eq!(
            c.at(anchor - Duration::from_secs(2)),
            origin - Duration::from_secs(2)
        );
    }

    /// Two isolates started apart, before and after a step of the wall
    /// clock, read one clock: an isolate's time origin plus its
    /// `performance.now()` is the same reading whenever it started.
    #[test]
    fn isolates_started_before_and_after_a_wall_clock_step_share_one_clock() {
        let anchor = Instant::now();
        let c = clock(Duration::from_secs(1_800_000_000), anchor);
        let first_start = anchor + Duration::from_millis(10);
        let second_start = anchor + Duration::from_secs(90); // after the step
        let later = anchor + Duration::from_secs(100);
        let first = c.at(first_start) + later.duration_since(first_start);
        let second = c.at(second_start) + later.duration_since(second_start);
        assert_eq!(first, second);
        assert_eq!(first, c.at(later));
    }

    /// The old per-isolate origin, taken from the wall clock at boot, moves
    /// with a step: isolates started on either side of it disagree by its
    /// size. (The integration tests in tests/cache.rs check that the cache
    /// clock does not.)
    #[test]
    fn a_wall_clock_step_moves_an_origin_taken_at_boot() {
        for step in [HOUR, Duration::ZERO] {
            let wall_at_anchor = Duration::from_secs(1_800_000_000);
            // The old scheme: each isolate's origin from the wall clock
            // when it boots; the wall clock stepped by `step` in between.
            let boot_a = Duration::from_secs(1);
            let boot_b = Duration::from_secs(50);
            let origin_a = origin_of_monotonic(|| wall_at_anchor + boot_a, || boot_a);
            let origin_b = origin_of_monotonic(|| wall_at_anchor + step + boot_b, || boot_b);
            assert_eq!(origin_b - origin_a, step, "old scheme, step {step:?}");
        }
    }

    #[test]
    fn a_clock_is_moved_forward_only() {
        let c = clock(Duration::from_secs(1_800_000_000), Instant::now());
        let now = c.now_ms();
        assert_eq!(c.not_before_ms(now - 5_000), c);
        let moved = c.not_before_ms(now + 3_600_000);
        let apart = moved.now_ms() as i64 - c.now_ms() as i64 - 3_600_000;
        assert!(apart.abs() <= 5, "{apart}");
    }

    #[test]
    fn a_shifted_clock_reads_the_shift_apart() {
        let c = clock(Duration::from_secs(1_800_000_000), Instant::now());
        let at = Instant::now();
        assert_eq!(c.shifted_ms(3_600_000).at(at), c.at(at) + HOUR);
        assert_eq!(c.shifted_ms(-3_600_000).at(at), c.at(at) - HOUR);
    }

    #[test]
    fn the_process_clock_starts_at_the_wall_clock() {
        let c = CacheClock::process();
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let diff = c.now().abs_diff(wall);
        assert!(diff < Duration::from_millis(50), "{diff:?}");
    }

    const ORIGIN: Duration = Duration::from_secs(1_700_000_000);
    const STEP: Duration = Duration::from_micros(1);

    /// Clocks that agree exactly (wall = ORIGIN + monotonic). Each read
    /// advances time by the next scripted delay (or STEP): a delay after
    /// read n is a preemption between read n and read n + 1.
    struct Clocks {
        mono: Cell<Duration>,
        delays: RefCell<VecDeque<Duration>>,
    }

    impl Clocks {
        fn new(delays: &[Duration]) -> Self {
            Self {
                mono: Cell::new(Duration::from_millis(3)),
                delays: RefCell::new(delays.iter().copied().collect()),
            }
        }

        fn read(&self) -> Duration {
            let now = self.mono.get();
            let delay = self.delays.borrow_mut().pop_front().unwrap_or(STEP);
            self.mono.set(now + delay);
            now
        }

        fn origin(&self) -> Duration {
            origin_of_monotonic(|| ORIGIN + self.read(), || self.read())
        }
    }

    fn error(origin: Duration) -> Duration {
        origin.abs_diff(ORIGIN)
    }

    #[test]
    fn a_preempted_clock_read_does_not_shift_the_origin_of_monotonic() {
        let preempted = Duration::from_millis(10);
        // deno_web's order, wall then monotonic, with the same preemption
        // between the reads: the origin is early by the whole delay.
        let clocks = Clocks::new(&[preempted]);
        let wall = ORIGIN + clocks.read();
        let deno = wall - clocks.read();
        assert_eq!(ORIGIN - deno, preempted);
        // Preempted before the wall read or after it: the wide bracket is
        // passed over for the next one.
        for delays in [[STEP, preempted], [preempted, STEP]] {
            let origin = Clocks::new(&delays).origin();
            assert!(error(origin) <= STEP, "{:?}", error(origin));
        }
    }

    #[test]
    fn without_a_tight_bracket_the_narrowest_one_is_used() {
        // Three reads per attempt. Every bracket is 2 ms wide except the
        // fifth (100 us before the wall read, 200 us after it).
        let mut delays = vec![Duration::from_millis(1); ORIGIN_ATTEMPTS * 3];
        delays[4 * 3] = Duration::from_micros(100);
        delays[4 * 3 + 1] = Duration::from_micros(200);
        let origin = Clocks::new(&delays).origin();
        assert_eq!(error(origin), Duration::from_micros(50));
    }
}
