// node:assert scenarios for tests/executor.rs (assert_follows_node). The
// same file runs under Node to compare the shapes.
const assert = require("node:assert");
const strict = require("node:assert/strict");

const caught = (fn) => {
  try {
    fn();
    return null;
  } catch (error) {
    return { name: error.name, code: error.code, message: error.message, actual: error.actual, expected: error.expected, operator: error.operator, generated: error.generatedMessage };
  }
};

exports.handler = async (req, res) => {
  const out = {};
  out.callable = typeof assert === "function";
  out.okAlias = assert.ok === assert.ok && typeof assert.ok === "function";
  out.strictSame = assert.strict === strict && strict.strict === strict;
  out.passes = [
    caught(() => assert(1)),
    caught(() => assert.ok("x")),
    caught(() => assert.strictEqual(1, 1)),
    caught(() => assert.deepStrictEqual({ a: [1, { b: 2 }], d: new Date(5), m: new Map([[1, 2]]), s: new Set([1]), u: new Uint8Array([1, 2]), buf: Buffer.from("ab") }, { a: [1, { b: 2 }], d: new Date(5), m: new Map([[1, 2]]), s: new Set([1]), u: new Uint8Array([1, 2]), buf: Buffer.from("ab") })),
    caught(() => assert.deepEqual({ a: 1 }, { a: "1" })),
    caught(() => assert.notDeepStrictEqual({ a: 1 }, { a: "1" })),
    caught(() => assert.throws(() => { throw new TypeError("bad"); }, TypeError)),
    caught(() => assert.throws(() => { throw new Error("bad thing"); }, /bad/)),
    caught(() => assert.throws(() => { throw Object.assign(new Error("x"), { code: "E1" }); }, { code: "E1" })),
    caught(() => assert.doesNotThrow(() => {})),
    caught(() => assert.ifError(null)),
    caught(() => assert.match("abc", /b/)),
    caught(() => assert.doesNotMatch("abc", /z/)),
    caught(() => strict.equal(1, 1)),
  ];
  out.failures = {
    falsy: caught(() => assert(0)),
    falsyMessage: caught(() => assert.ok(false, "custom")),
    noArgs: caught(() => assert.ok()),
    strictEqual: caught(() => assert.strictEqual(1, 2)),
    strictEqualMessage: caught(() => assert.strictEqual(1, 2, "nope")),
    notStrictEqual: caught(() => assert.notStrictEqual(1, 1)),
    deepStrict: caught(() => assert.deepStrictEqual({ a: 1 }, { a: "1" })),
    deepStrictProto: caught(() => assert.deepStrictEqual([1], { 0: 1, length: 1 })),
    looseEqual: caught(() => assert.equal(1, 2)),
    throwsMissing: caught(() => assert.throws(() => {})),
    throwsWrongType: caught(() => assert.throws(() => { throw new Error("x"); }, TypeError)),
    throwsRegexMiss: caught(() => assert.throws(() => { throw new Error("x"); }, /y/)),
    doesNotThrow: caught(() => assert.doesNotThrow(() => { throw new Error("boom"); })),
    ifError: caught(() => assert.ifError(new Error("inner"))),
    fail: caught(() => assert.fail()),
    failMessage: caught(() => assert.fail("explicit")),
    match: caught(() => assert.match("abc", /z/)),
    strictLoose: caught(() => strict.equal(1, "1")),
    errorMessage: caught(() => assert.strictEqual(1, 2, new RangeError("as error"))),
  };
  out.rejects = await assert.rejects(Promise.reject(new Error("r")), /r/).then(() => "ok", (e) => e.code ?? String(e));
  out.rejectsMissing = await assert.rejects(Promise.resolve(1)).then(() => "ok", (e) => e.code);
  out.doesNotReject = await assert.doesNotReject(async () => 1).then(() => "ok", (e) => e.code);
  out.rejectsBadArg = await assert.rejects(42).then(() => "ok", (e) => e.code);
  out.unsupported = ["CallTracker", "partialDeepStrictEqual", "Assert"].map((k) => { try { typeof assert[k] === "function" && (k === "Assert" ? new assert[k]() : assert[k]()); return "no error"; } catch (e) { return e.code; } });
  out.keys = Object.keys(assert).filter((k) => typeof assert[k] === "function").sort();
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
