// Statistics for paired benchmark comparisons: medians, a seeded random
// generator (so a rerun reproduces orders and intervals), and paired
// bootstrap confidence intervals. No dependencies.

/** Median of the finite values; null if there are none. */
export function median(xs) {
  const v = xs.filter((x) => Number.isFinite(x)).sort((a, b) => a - b);
  if (!v.length) return null;
  const m = Math.floor(v.length / 2);
  return v.length % 2 ? v[m] : (v[m - 1] + v[m]) / 2;
}

/** Quantile `q` (0–1) of sorted values, linear interpolation between ranks. */
export function quantile(sorted, q) {
  if (!sorted.length) return null;
  const at = (sorted.length - 1) * q;
  const lo = Math.floor(at);
  const hi = Math.ceil(at);
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (at - lo);
}

/** mulberry32: a small seeded generator of numbers in [0, 1). */
export function prng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** A copy of `items` in a random order drawn from `seed` (Fisher–Yates). */
export function shuffled(items, seed) {
  const next = prng(seed);
  const out = [...items];
  for (let i = out.length - 1; i > 0; i--) {
    const j = Math.floor(next() * (i + 1));
    [out[i], out[j]] = [out[j], out[i]];
  }
  return out;
}

/**
 * Paired bootstrap of the median relative change from `pairs` of
 * [baseline, candidate] measurements (one pair per round, the two runs of
 * a round side by side): the pairs are resampled with replacement, which
 * keeps each round's shared conditions together. Returns the median
 * change and its percentile confidence interval, as fractions
 * (+0.03 = candidate 3 % higher), or nulls with fewer than two pairs.
 */
export function pairedBootstrap(pairs, { resamples = 10000, level = 0.95, seed = 1 } = {}) {
  const changes = pairs
    .filter(([b, c]) => Number.isFinite(b) && Number.isFinite(c) && b !== 0)
    .map(([b, c]) => (c - b) / Math.abs(b));
  const n = changes.length;
  const estimate = median(changes);
  if (n < 2) return { n, estimate, lower: null, upper: null };
  const next = prng(seed);
  const stats = new Float64Array(resamples);
  const sample = new Array(n);
  for (let r = 0; r < resamples; r++) {
    for (let i = 0; i < n; i++) sample[i] = changes[Math.floor(next() * n)];
    stats[r] = median(sample);
  }
  stats.sort();
  const tail = (1 - level) / 2;
  return { n, estimate, lower: quantile(stats, tail), upper: quantile(stats, 1 - tail) };
}

/**
 * A gate on a relative change: `<=X` passes when the interval's upper
 * bound is at most X (a regression limit, or a required reduction when X
 * is negative); `>=X` when its lower bound is at least X. X in percent.
 * INSUFFICIENT with fewer than `minPairs` pairs: never a pass.
 */
export function judge(result, gate, minPairs = 5) {
  const m = /^(<=|>=)([+-]?\d+(?:\.\d+)?)%?$/.exec(gate);
  if (!m) throw new Error(`gate "${gate}": expected <=X% or >=X%`);
  const limit = Number(m[2]) / 100;
  if (result.n < minPairs || result.lower == null) return "INSUFFICIENT";
  const pass = m[1] === "<=" ? result.upper <= limit : result.lower >= limit;
  return pass ? "PASS" : "FAIL";
}
