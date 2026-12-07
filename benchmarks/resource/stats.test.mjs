// node --test benchmarks/resource/stats.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";
import { judge, median, pairedBootstrap, prng, quantile, shuffled } from "./stats.mjs";

test("median and quantile", () => {
  assert.equal(median([3, 1, 2]), 2);
  assert.equal(median([4, 1, 3, 2]), 2.5);
  assert.equal(median([NaN, null]), null);
  assert.equal(quantile([0, 10], 0.25), 2.5);
});

test("the generator and shuffles repeat for a seed", () => {
  const a = prng(7), b = prng(7);
  for (let i = 0; i < 5; i++) assert.equal(a(), b());
  const items = ["a", "b", "c", "d", "e"];
  assert.deepEqual(shuffled(items, 3), shuffled(items, 3));
  assert.deepEqual([...shuffled(items, 3)].sort(), items);
  // Different rounds get different orders (not always, but for these seeds).
  assert.notDeepEqual(shuffled(items, 1), shuffled(items, 2));
});

test("a constant change has a tight interval around it", () => {
  const pairs = [100, 110, 90, 105, 95].map((b) => [b, b * 1.1]);
  const r = pairedBootstrap(pairs, { seed: 1 });
  assert.equal(r.n, 5);
  assert.ok(Math.abs(r.estimate - 0.1) < 1e-12);
  assert.ok(Math.abs(r.lower - 0.1) < 1e-12 && Math.abs(r.upper - 0.1) < 1e-12);
});

test("noisy changes give an interval that contains the median", () => {
  const changes = [-0.04, 0.01, 0.02, 0.05, -0.01, 0.03, 0.0];
  const r = pairedBootstrap(changes.map((c) => [100, 100 * (1 + c)]), { seed: 9 });
  assert.ok(r.lower <= r.estimate && r.estimate <= r.upper, JSON.stringify(r));
  assert.ok(r.lower < 0 && r.upper > 0, JSON.stringify(r));
  assert.deepEqual(r, pairedBootstrap(changes.map((c) => [100, 100 * (1 + c)]), { seed: 9 }));
});

test("gates use the bound on the side that matters", () => {
  const r = { n: 5, estimate: 0.02, lower: 0.01, upper: 0.035 };
  assert.equal(judge(r, "<=3%"), "FAIL"); // upper bound above +3 %
  assert.equal(judge(r, "<=5%"), "PASS");
  assert.equal(judge(r, ">=-3%"), "PASS");
  const reduction = { n: 6, estimate: -0.2, lower: -0.25, upper: -0.16 };
  assert.equal(judge(reduction, "<=-15%"), "PASS"); // at least 15 % lower, CI-bounded
  assert.equal(judge({ ...reduction, upper: -0.14 }, "<=-15%"), "FAIL");
  assert.equal(judge({ ...r, n: 4 }, "<=5%"), "INSUFFICIENT");
  assert.throws(() => judge(r, "< 3"));
});

test("pairs with a missing or zero baseline are left out", () => {
  const r = pairedBootstrap([[0, 1], [null, 1], [100, 101], [100, 102]], { seed: 1 });
  assert.equal(r.n, 2);
});
