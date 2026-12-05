// Tests for the pure helpers of the database suite (ecosystem-db-lib.mjs):
//
//   node --test tests/compat/ecosystem-db-lib.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { sameConnectionCounts } from "./ecosystem-db-lib.mjs";

const before = { "ecodb.pg.warm.a": 2, "ecodb.postgres.warm.a": 1, "ecodb.pg.warm.b": 2 };

test("the same counts in another order are the same", () => {
  const reordered = { "ecodb.pg.warm.b": 2, "ecodb.pg.warm.a": 2, "ecodb.postgres.warm.a": 1 };
  // What the order-sensitive comparison got wrong.
  assert.notEqual(JSON.stringify(before), JSON.stringify(reordered));
  assert.equal(sameConnectionCounts(before, reordered), true);
  assert.equal(sameConnectionCounts(reordered, before), true);
  assert.equal(sameConnectionCounts({}, {}), true);
});

test("a missing connection name differs", () => {
  const { "ecodb.pg.warm.b": _closed, ...after } = before;
  assert.equal(sameConnectionCounts(before, after), false);
  assert.equal(sameConnectionCounts(before, {}), false);
});

test("an extra connection name differs", () => {
  assert.equal(sameConnectionCounts(before, { ...before, "ecodb.mysql2.warm.a": 1 }), false);
  assert.equal(sameConnectionCounts({}, { "ecodb.pg.warm.a": 1 }), false);
});

test("a changed count differs, up or down", () => {
  assert.equal(sameConnectionCounts(before, { ...before, "ecodb.pg.warm.a": 3 }), false);
  assert.equal(sameConnectionCounts(before, { ...before, "ecodb.pg.warm.a": 1 }), false);
});

test("a name reported with 0 connections is the same as an absent one", () => {
  assert.equal(sameConnectionCounts(before, { ...before, "ecodb.pg.warm.c": 0 }), true);
});

test("counts are compared as numbers, not coerced", () => {
  assert.equal(sameConnectionCounts({ "ecodb.pg.warm.a": 2 }, { "ecodb.pg.warm.a": "2" }), false);
});
