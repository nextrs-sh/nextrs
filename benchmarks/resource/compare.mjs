// Paired comparison of two variants of a `run.mjs profile` series, from
// summarize.mjs's JSON:
//
//   node benchmarks/resource/compare.mjs SUMMARY.json --baseline LABEL --candidate LABEL \
//     [--metric NAME[:GATE]]... [--min-pairs 5] [--resamples 10000] [--seed 1] [--json OUT]
//
// NAME is a field of a run (idleMiB, idleAnonMiB, idlePssMiB, peakMiB,
// peakAnonMiB, readyMs, recoveredAnonMiB, ...) or phase.PHASE.FIELD (rps,
// p50, p99, p999, cpuMsPerOk, peakMiB, ...). GATE is <=X% or >=X% on the
// relative change candidate vs baseline (stats.mjs `judge`): for example
// `phase.steady.cpuMsPerOk:<=3%`, `phase.steady.rps:>=-3%`,
// `peakMiB:<=-15%` (a reduction of at least 15 %).
//
// Runs are paired by container configuration and round (each round runs
// both variants, interleaved). A run is invalid, and its pair left out,
// when it failed (error, OOM kill), had failed requests (a status or body
// mismatch, an I/O error or a timeout: the correctness check of every
// run), was contended (CPU steal), or belongs to a round whose preflight
// failed. Every invalid run and unpaired run is listed with its reason;
// nothing is dropped silently. Per metric: the medians, the median paired
// change with its 95 % paired bootstrap interval, the baseline's
// run-to-run spread (the noise floor), and the gate's verdict. Exits 1 if
// a gate fails or has too few pairs.
import { readFileSync, writeFileSync } from "node:fs";
import { judge, median, pairedBootstrap } from "./stats.mjs";

const args = process.argv.slice(2);
const file = args[0];
const opt = (k, d) => {
  const i = args.indexOf(`--${k}`);
  return i > 0 ? args[i + 1] : d;
};
const metrics = args.flatMap((a, i) => (a === "--metric" ? [args[i + 1]] : []));
const baseline = opt("baseline");
const candidate = opt("candidate");
if (!file || !baseline || !candidate) {
  console.error("usage: compare.mjs SUMMARY.json --baseline LABEL --candidate LABEL [--metric NAME[:GATE]]...");
  process.exit(2);
}
const minPairs = Number(opt("min-pairs", 5));
const resamples = Number(opt("resamples", 10000));
const seed = Number(opt("seed", 1));
const runs = JSON.parse(readFileSync(file, "utf8"));
const discardedRounds = new Set(
  String(opt("discarded-rounds", ""))
    .split(",")
    .filter(Boolean)
    .map(Number),
);

function invalid(run) {
  if (discardedRounds.has(run.round)) return "round failed preflight";
  if (run.oom) return "OOM kill";
  if (run.error) return `error: ${String(run.error).slice(0, 60)}`;
  if (run.failedRequests > 0) return `${run.failedRequests} failed requests (status/body mismatch, I/O, timeout)`;
  if (run.contended) return `contended (CPU steal ${run.maxStealPct?.toFixed(1)} %)`;
  return null;
}

function value(run, name) {
  const [head, phase, field] = name.split(".");
  if (head === "phase") return run.phases?.[phase]?.[field] ?? null;
  return run[name] ?? null;
}

const key = (r) => `${r.memory}:${r.cpus}`;
const ledger = [];
const byCell = new Map();
for (const run of runs.filter((r) => r.label === baseline || r.label === candidate)) {
  const why = invalid(run);
  ledger.push({ label: run.label, config: key(run), round: run.round, status: why ? "invalid" : "valid", reason: why });
  if (why) continue;
  const cell = `${key(run)}#${run.round}`;
  const entry = byCell.get(cell) ?? {};
  const side = run.label === baseline ? "base" : "cand";
  if (entry[side]) {
    ledger.push({ label: run.label, config: key(run), round: run.round, status: "duplicate", reason: "a second run of this variant in this cell and round; the first is used" });
    continue;
  }
  entry[side] = run;
  byCell.set(cell, entry);
}
for (const [cell, e] of byCell) {
  if (!e.base || !e.cand) {
    const present = e.base ?? e.cand;
    ledger.push({ label: present.label, config: key(present), round: present.round, status: "unpaired", reason: `no valid ${e.base ? candidate : baseline} run in this round` });
  }
}
// Every configuration either variant ran in gets a table, so one without
// valid pairs reports INSUFFICIENT instead of disappearing.
const configs = new Set(ledger.map((l) => l.config));
const pairsByConfig = new Map([...configs].map((c) => [c, []]));
for (const e of byCell.values()) {
  if (!e.base || !e.cand) continue;
  const list = pairsByConfig.get(key(e.base)) ?? [];
  list.push(e);
  pairsByConfig.set(key(e.base), list);
}

const pct = (x) => (x == null ? "–" : `${x >= 0 ? "+" : ""}${(100 * x).toFixed(1)} %`);
const num = (x) => (x == null ? "–" : x.toFixed(x >= 100 ? 0 : 2));
const results = [];
const lines = [`# ${candidate} vs ${baseline}`, "", `Source: ${file}. Paired bootstrap: ${resamples} resamples, seed ${seed}, 95 % interval; gates need ${minPairs} pairs.`, ""];
let failed = false;
for (const label of [baseline, candidate]) {
  if (!runs.some((r) => r.label === label)) {
    lines.push(`**No run is labelled \`${label}\`** (labels: ${[...new Set(runs.map((r) => r.label))].join(", ")}).`, "");
    failed = true;
  }
}
for (const [config, pairs] of [...pairsByConfig].sort()) {
  lines.push(`## ${config} (${pairs.length} pairs)`, "", "| Metric | Baseline median | Candidate median | Change (median) | 95 % CI | Baseline spread | Gate | Verdict |", "|---|---|---|---|---|---|---|---|");
  for (const spec of metrics) {
    const [name, gate] = spec.split(":");
    const values = pairs.map((p) => [value(p.base, name), value(p.cand, name)]);
    const r = pairedBootstrap(values, { resamples, seed });
    const base = values.map((v) => v[0]).filter(Number.isFinite);
    const bm = median(base);
    const spread = base.length > 1 && bm ? (Math.max(...base) - Math.min(...base)) / Math.abs(bm) : null;
    const verdict = gate ? judge(r, gate, minPairs) : "report";
    if (verdict === "FAIL" || verdict === "INSUFFICIENT") failed = true;
    results.push({ config, metric: name, gate: gate ?? null, verdict, ...r, baselineMedian: bm, candidateMedian: median(values.map((v) => v[1])), baselineSpread: spread });
    lines.push(`| ${name} | ${num(bm)} | ${num(median(values.map((v) => v[1])))} | ${pct(r.estimate)} | ${pct(r.lower)} to ${pct(r.upper)} | ${pct(spread)} | ${gate ?? "–"} | ${verdict} |`);
  }
  lines.push("");
}
const notValid = ledger.filter((l) => l.status !== "valid");
lines.push(`## Invalid and unpaired runs (${notValid.length})`, "");
if (notValid.length) {
  lines.push("| Variant | Config | Round | Status | Reason |", "|---|---|---|---|---|");
  for (const l of notValid) lines.push(`| ${l.label} | ${l.config} | ${l.round} | ${l.status} | ${l.reason} |`);
} else lines.push("None.");
console.log(lines.join("\n"));
const json = opt("json");
if (json) writeFileSync(json, JSON.stringify({ baseline, candidate, seed, resamples, minPairs, results, ledger }, null, 1));
process.exitCode = failed ? 1 : 0;
