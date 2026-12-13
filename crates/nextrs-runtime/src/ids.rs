//! Handles an isolate gives JavaScript for its requests, fetches and TLS
//! contexts.
//!
//! A counter that wraps around must never land on a handle still in use:
//! the new resource would replace the live one in its table (cancelling
//! it), and the old owner's later calls would reach the new resource. Ids
//! also stay within a small integer (`#[smi]` op arguments are 31-bit).

/// The largest id handed out.
pub(crate) const MAX_ID: u32 = i32::MAX as u32;

/// Advances `next` to the next id from 1 to [`MAX_ID`] that `in_use` does
/// not claim, and returns it. Terminates while fewer than [`MAX_ID`] ids are
/// in use (each table is bounded far below that).
pub(crate) fn next_free(next: &mut u32, in_use: impl Fn(u32) -> bool) -> u32 {
    loop {
        *next = if *next >= MAX_ID { 1 } else { *next + 1 };
        if !in_use(*next) {
            return *next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn counts_from_one() {
        let mut next = 0;
        assert_eq!(next_free(&mut next, |_| false), 1);
        assert_eq!(next_free(&mut next, |_| false), 2);
    }

    #[test]
    fn wraps_to_one_and_skips_ids_still_in_use() {
        // Started at the boundary instead of after 2^31 requests: a long
        // stream holds id 1 and the last id while the counter wraps.
        let live: HashSet<u32> = [1, 2, MAX_ID].into_iter().collect();
        let mut next = MAX_ID - 2;
        assert_eq!(next_free(&mut next, |id| live.contains(&id)), MAX_ID - 1);
        // MAX_ID, 1 and 2 are live: skipped, never handed out again.
        assert_eq!(next_free(&mut next, |id| live.contains(&id)), 3);
        assert_eq!(next, 3);
    }

    #[test]
    fn never_exceeds_a_small_integer_or_returns_zero() {
        // A counter left above the range (u32::MAX) restarts at 1.
        let mut next = u32::MAX;
        assert_eq!(next_free(&mut next, |_| false), 1);
        let mut next = MAX_ID;
        let id = next_free(&mut next, |id| id == 1);
        assert_eq!(id, 2);
        assert!(i32::try_from(MAX_ID).is_ok());
    }
}
