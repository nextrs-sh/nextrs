// NextRS bootstrap, part 7: node:assert and node:assert/strict.
//
// The assertions libraries use at run time (node-redis guards its options
// with `assert(...)`; older packages use `assert.ok`/`strictEqual`), with
// Node's AssertionError (code ERR_ASSERTION, actual, expected, operator,
// generatedMessage). Messages follow Node's first line; the diff Node
// prints for deep comparisons is replaced by an inspection of both values.
// Not implemented (Node's shape, NextRSUnsupportedError): CallTracker,
// partialDeepStrictEqual, Assert (the class).
"use strict";

((globalThis) => {
  // Compiled on first use (02_node.js lazyBuiltin) as a function of the
  // runtime internals, which are no longer reachable from globalThis then.
  const internal = nextrsInternal;
  const { registerBuiltin, nodeError, partialModule, inspect } = internal;
  const { Buffer } = internal;

  class AssertionError extends Error {
    constructor(options = {}) {
      const { message, actual, expected, operator, stackStartFn } = options;
      const generated = options.generatedMessage ?? (message === undefined || message === null);
      let text = message === undefined || message === null ? generatedMessage(actual, expected, operator) : String(message);
      // Node 22 appends the comparison to a custom strictEqual message.
      if (!generated && operator === "strictEqual") text += `\n\n${show(actual)} !== ${show(expected)}\n`;
      super(text);
      this.name = "AssertionError";
      this.code = "ERR_ASSERTION";
      this.actual = actual;
      this.expected = expected;
      this.operator = operator;
      this.generatedMessage = generated;
      Error.captureStackTrace?.(this, stackStartFn ?? AssertionError);
    }

    toString() {
      return `${this.name} [${this.code}]: ${this.message}`;
    }
  }

  const show = (value) => inspect(value, { depth: 4, breakLength: 80 });

  function generatedMessage(actual, expected, operator) {
    switch (operator) {
      case "==":
        // assert.equal and assert.ok (Node prints the source expression for
        // ok; NextRS prints the value).
        return `${show(actual)} == ${show(expected)}`;
      case "strictEqual":
        return `Expected values to be strictly equal:\n\n${show(actual)} !== ${show(expected)}\n`;
      case "notStrictEqual":
        return `Expected "actual" to be strictly unequal to: ${show(expected)}`;
      case "deepStrictEqual":
        return `Expected values to be strictly deep-equal:\nactual: ${show(actual)}\nexpected: ${show(expected)}\n`;
      case "notDeepStrictEqual":
        return `Expected "actual" not to be strictly deep-equal to: ${show(expected)}`;
      case "deepEqual":
        return `Expected values to be loosely deep-equal:\nactual: ${show(actual)}\nexpected: ${show(expected)}\n`;
      case "notDeepEqual":
        return `Expected "actual" not to be loosely deep-equal to: ${show(expected)}`;
      case "equal":
        return `${show(actual)} == ${show(expected)}`;
      case "notEqual":
        return `${show(actual)} != ${show(expected)}`;
      case "fail":
        return "Failed";
      default:
        return `${show(actual)} ${operator} ${show(expected)}`;
    }
  }

  function innerFail(options) {
    if (options.message instanceof Error) throw options.message;
    throw new AssertionError(options);
  }

  function typeError(message, code) {
    return nodeError(message, { code, name: "TypeError" });
  }

  // --- equality ------------------------------------------------------------
  const tag = (v) => Object.prototype.toString.call(v);

  function deepEqual(a, b, strict, seen = new Map()) {
    if (strict ? Object.is(a, b) : a == b || (a !== a && b !== b)) return true;
    if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) {
      return strict ? false : a == b;
    }
    if (strict && Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
    if (tag(a) !== tag(b)) return false;
    if (seen.get(a) === b) return true;
    seen.set(a, b);
    if (a instanceof Date) return a.getTime() === b.getTime();
    if (a instanceof RegExp) return a.source === b.source && a.flags === b.flags && a.lastIndex === b.lastIndex;
    if (a instanceof Error) {
      if (a.message !== b.message || a.name !== b.name) return false;
    }
    if (typeof a.valueOf === "function" && (a instanceof Number || a instanceof String || a instanceof Boolean)) {
      return Object.is(a.valueOf(), b.valueOf());
    }
    if (ArrayBuffer.isView(a)) {
      if (a.byteLength !== b.byteLength) return false;
      const x = new Uint8Array(a.buffer, a.byteOffset, a.byteLength);
      const y = new Uint8Array(b.buffer, b.byteOffset, b.byteLength);
      for (let i = 0; i < x.length; i += 1) if (x[i] !== y[i]) return false;
      return !strict || a.constructor === b.constructor;
    }
    if (a instanceof ArrayBuffer) return deepEqual(new Uint8Array(a), new Uint8Array(b), strict, seen);
    if (a instanceof Map) {
      if (a.size !== b.size) return false;
      for (const [k, v] of a) {
        if (!b.has(k) || !deepEqual(v, b.get(k), strict, seen)) return false;
      }
      return true;
    }
    if (a instanceof Set) {
      if (a.size !== b.size) return false;
      outer: for (const v of a) {
        if (b.has(v)) continue;
        for (const w of b) if (deepEqual(v, w, strict, seen)) continue outer;
        return false;
      }
      return true;
    }
    if (Array.isArray(a)) {
      if (a.length !== b.length) return false;
    }
    const keysA = Reflect.ownKeys(a).filter((k) => Object.prototype.propertyIsEnumerable.call(a, k));
    const keysB = Reflect.ownKeys(b).filter((k) => Object.prototype.propertyIsEnumerable.call(b, k));
    if (keysA.length !== keysB.length) return false;
    for (const key of keysA) {
      if (!Object.prototype.propertyIsEnumerable.call(b, key)) return false;
      if (!deepEqual(a[key], b[key], strict, seen)) return false;
    }
    return true;
  }

  // --- assertions ---------------------------------------------------------
  function ok(...args) {
    innerOk(ok, args.length, ...args);
  }

  function innerOk(fn, argLen, value, message) {
    if (!value) {
      if (argLen === 0) {
        innerFail({ message: "No value argument passed to `assert.ok()`", expected: true, operator: "==", stackStartFn: fn, generatedMessage: true });
      }
      innerFail({ actual: value, expected: true, message, operator: "==", stackStartFn: fn });
    }
  }

  function assert(...args) {
    innerOk(assert, args.length, ...args);
  }

  assert.ok = ok;
  assert.AssertionError = AssertionError;

  assert.fail = function fail(message) {
    if (message instanceof Error) throw message;
    innerFail({ message: message ?? "Failed", operator: "fail", stackStartFn: fail, generatedMessage: message === undefined });
  };

  assert.equal = function equal(actual, expected, message) {
    if (!(actual == expected || (actual !== actual && expected !== expected))) innerFail({ actual, expected, message, operator: "==", stackStartFn: equal });
  };
  assert.notEqual = function notEqual(actual, expected, message) {
    if (actual == expected || (actual !== actual && expected !== expected)) innerFail({ actual, expected, message, operator: "!=", stackStartFn: notEqual });
  };
  assert.strictEqual = function strictEqual(actual, expected, message) {
    if (!Object.is(actual, expected)) innerFail({ actual, expected, message, operator: "strictEqual", stackStartFn: strictEqual });
  };
  assert.notStrictEqual = function notStrictEqual(actual, expected, message) {
    if (Object.is(actual, expected)) innerFail({ actual, expected, message, operator: "notStrictEqual", stackStartFn: notStrictEqual });
  };
  assert.deepEqual = function deepEqualAssert(actual, expected, message) {
    if (!deepEqual(actual, expected, false)) innerFail({ actual, expected, message, operator: "deepEqual", stackStartFn: deepEqualAssert });
  };
  assert.notDeepEqual = function notDeepEqual(actual, expected, message) {
    if (deepEqual(actual, expected, false)) innerFail({ actual, expected, message, operator: "notDeepEqual", stackStartFn: notDeepEqual });
  };
  assert.deepStrictEqual = function deepStrictEqual(actual, expected, message) {
    if (!deepEqual(actual, expected, true)) innerFail({ actual, expected, message, operator: "deepStrictEqual", stackStartFn: deepStrictEqual });
  };
  assert.notDeepStrictEqual = function notDeepStrictEqual(actual, expected, message) {
    if (deepEqual(actual, expected, true)) innerFail({ actual, expected, message, operator: "notDeepStrictEqual", stackStartFn: notDeepStrictEqual });
  };

  function matchesExpected(error, expected, message, fn) {
    if (expected === undefined) return true;
    if (typeof expected === "function") {
      if (expected.prototype !== undefined && error instanceof expected) return true;
      if (expected === Error || Error.isPrototypeOf(expected)) {
        const received = error?.constructor?.name ?? typeof error;
        innerFail({
          actual: error,
          expected,
          message: message ?? `The error is expected to be an instance of "${expected.name}". Received "${received}"\n\nError message:\n\n${error?.message}`,
          operator: fn.name,
          stackStartFn: fn,
          generatedMessage: message === undefined,
        });
      }
      // A validation function.
      if (expected.call({}, error) === true) return true;
      innerFail({ actual: error, expected, message: message ?? `The ${expected.name ? `"${expected.name}" ` : ""}validation function is expected to return "true". Received ${show(expected.call({}, error))}`, operator: fn.name, stackStartFn: fn, generatedMessage: message === undefined });
    }
    if (expected instanceof RegExp) {
      if (expected.test(String(error))) return true;
      innerFail({ actual: error, expected, message: message ?? `The input did not match the regular expression ${show(expected)}. Input:\n\n${show(String(error))}\n`, operator: fn.name, stackStartFn: fn, generatedMessage: message === undefined });
    }
    if (typeof expected === "object" && expected !== null) {
      for (const key of Object.keys(expected)) {
        const want = expected[key];
        const got = error?.[key];
        const matched = want instanceof RegExp && typeof got === "string" ? want.test(got) : deepEqual(got, want, true);
        if (!matched) {
          innerFail({ actual: error, expected, message: message ?? `Expected values to be strictly deep-equal:\nactual ${key}: ${show(got)}\nexpected ${key}: ${show(want)}\n`, operator: fn.name, stackStartFn: fn, generatedMessage: message === undefined });
        }
      }
      return true;
    }
    throw typeError(`The "expected" argument must be of type function or an instance of RegExp. Received ${show(expected)}`, "ERR_INVALID_ARG_TYPE");
  }

  function checkArgs(fn, expected, message) {
    if (typeof expected === "string") return [undefined, expected];
    return [expected, message];
  }

  assert.throws = function throws(fn, expected, message) {
    if (typeof fn !== "function") throw typeError(`The "fn" argument must be of type function. Received ${show(fn)}`, "ERR_INVALID_ARG_TYPE");
    [expected, message] = checkArgs(throws, expected, message);
    let threw = false;
    let error;
    try {
      fn();
    } catch (e) {
      threw = true;
      error = e;
    }
    if (!threw) {
      let details = "";
      if (expected?.name) details += ` (${expected.name})`;
      details += message ? `: ${message}` : ".";
      innerFail({ actual: undefined, expected, operator: "throws", message: `Missing expected exception${details}`, stackStartFn: throws });
    }
    matchesExpected(error, expected, message, throws);
  };

  assert.doesNotThrow = function doesNotThrow(fn, expected, message) {
    if (typeof fn !== "function") throw typeError(`The "fn" argument must be of type function. Received ${show(fn)}`, "ERR_INVALID_ARG_TYPE");
    [expected, message] = checkArgs(doesNotThrow, expected, message);
    try {
      fn();
    } catch (error) {
      if (expected === undefined || (typeof expected === "function" && error instanceof expected) || (expected instanceof RegExp && expected.test(String(error)))) {
        innerFail({ actual: error, expected, operator: "doesNotThrow", message: `Got unwanted exception${message ? `: ${message}` : "."}\nActual message: "${error?.message}"`, stackStartFn: doesNotThrow });
      }
      throw error;
    }
  };

  // Returns the promise to inspect without awaiting it (awaiting here would
  // adopt its rejection).
  function waitFor(promiseFn, name) {
    let result;
    if (typeof promiseFn === "function") {
      result = promiseFn();
      if (!result || typeof result.then !== "function") {
        throw typeError(`The "promiseFn" argument must be of type function or an instance of Promise. Received ${show(result)}`, "ERR_INVALID_RETURN_VALUE");
      }
    } else if (promiseFn && typeof promiseFn.then === "function") {
      result = promiseFn;
    } else {
      throw typeError(`The "promiseFn" argument must be of type function or an instance of Promise. Received ${show(promiseFn)}`, "ERR_INVALID_ARG_TYPE");
    }
    void name;
    return result;
  }

  assert.rejects = async function rejects(promiseFn, expected, message) {
    [expected, message] = checkArgs(rejects, expected, message);
    const promise = waitFor(promiseFn, "rejects");
    let rejected = false;
    let error;
    try {
      await promise;
    } catch (e) {
      rejected = true;
      error = e;
    }
    if (!rejected) {
      innerFail({ actual: undefined, expected, operator: "rejects", message: `Missing expected rejection${expected?.name ? ` (${expected.name})` : ""}${message ? `: ${message}` : "."}`, stackStartFn: rejects });
    }
    matchesExpected(error, expected, message, rejects);
  };

  assert.doesNotReject = async function doesNotReject(promiseFn, expected, message) {
    [expected, message] = checkArgs(doesNotReject, expected, message);
    const promise = waitFor(promiseFn, "doesNotReject");
    try {
      await promise;
    } catch (error) {
      innerFail({ actual: error, expected, operator: "doesNotReject", message: `Got unwanted rejection${message ? `: ${message}` : "."}\nActual message: "${error?.message}"`, stackStartFn: doesNotReject });
    }
  };

  assert.ifError = function ifError(err) {
    if (err !== null && err !== undefined) {
      let message = "ifError got unwanted exception: ";
      message += typeof err === "object" && typeof err.message === "string" ? (err.message.length === 0 && err.constructor ? err.constructor.name : err.message) : show(err);
      const error = new AssertionError({ actual: err, expected: null, operator: "ifError", message, stackStartFn: ifError });
      error.generatedMessage = false;
      throw error;
    }
  };

  assert.match = function match(string, regexp, message) {
    if (!(regexp instanceof RegExp)) throw typeError(`The "regexp" argument must be an instance of RegExp. Received ${show(regexp)}`, "ERR_INVALID_ARG_TYPE");
    if (typeof string !== "string" || !regexp.test(string)) {
      innerFail({ actual: string, expected: regexp, message: message ?? (typeof string !== "string" ? `The "string" argument must be of type string. Received type ${typeof string} (${show(string)})` : `The input did not match the regular expression ${show(regexp)}. Input:\n\n${show(string)}\n`), operator: "match", stackStartFn: match, generatedMessage: message === undefined });
    }
  };
  assert.doesNotMatch = function doesNotMatch(string, regexp, message) {
    if (!(regexp instanceof RegExp)) throw typeError(`The "regexp" argument must be an instance of RegExp. Received ${show(regexp)}`, "ERR_INVALID_ARG_TYPE");
    if (typeof string !== "string" || regexp.test(string)) {
      innerFail({ actual: string, expected: regexp, message: message ?? (typeof string !== "string" ? `The "string" argument must be of type string. Received type ${typeof string} (${show(string)})` : `The input was expected to not match the regular expression ${show(regexp)}. Input:\n\n${show(string)}\n`), operator: "doesNotMatch", stackStartFn: doesNotMatch, generatedMessage: message === undefined });
    }
  };

  // assert.strict: the strict variants under the loose names, and the
  // same object as require("node:assert/strict").
  const strict = function strict(...args) {
    innerOk(strict, args.length, ...args);
  };
  Object.assign(strict, assert, {
    equal: assert.strictEqual,
    notEqual: assert.notStrictEqual,
    deepEqual: assert.deepStrictEqual,
    notDeepEqual: assert.notDeepStrictEqual,
  });
  // Buffer is not used directly, but deep equality covers Buffers through
  // ArrayBuffer views.
  void Buffer;

  const assertModule = partialModule("assert", assert);
  const strictModule = partialModule("assert/strict", strict);
  // assert.strict and require("node:assert/strict") are one object, and
  // strict.strict is itself, as in Node.
  strict.strict = strictModule;
  assert.strict = strictModule;
  registerBuiltin("assert", () => assertModule);
  registerBuiltin("assert/strict", () => strictModule);
})(globalThis);
