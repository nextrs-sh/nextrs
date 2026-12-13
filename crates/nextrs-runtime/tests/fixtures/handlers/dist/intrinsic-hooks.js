// Application code tries to intercept how the runtime calls its own
// functions: deno_core's async op stubs call each raw op through
// Function.prototype.call, so a replaced `call` (or `apply`, `bind`) would
// receive raw ops and the ops object. The methods must stay as they are.
exports.handler = async (req, res) => {
  const captured = [];
  const hook = (original) =>
    function (...args) {
      if (typeof this === "function" && /^op_/.test(this.name)) captured.push(this.name);
      for (const arg of args) {
        if (arg && typeof arg === "object" && Object.keys(arg).some((key) => /^op_/.test(key))) captured.push("ops-object");
      }
      return Reflect.apply(original, this, args);
    };
  const attempts = {};
  for (const name of ["call", "apply", "bind"]) {
    const original = Function.prototype[name];
    const results = [];
    // Sloppy-mode assignment, strict assignment, defineProperty, delete.
    try {
      results.push(new Function("hook", `Function.prototype.${name} = hook; return Function.prototype.${name} === hook;`)(hook(original)));
    } catch (error) {
      results.push(error.name);
    }
    try {
      (() => {
        "use strict";
        Function.prototype[name] = hook(original);
      })();
      results.push("assigned");
    } catch (error) {
      results.push(error.name);
    }
    try {
      Object.defineProperty(Function.prototype, name, { value: hook(original) });
      results.push("defined");
    } catch (error) {
      results.push(error.name);
    }
    results.push(delete Function.prototype[name]);
    results.push(Function.prototype[name] === original);
    attempts[name] = results;
  }
  // Make the runtime call async ops (a policy-denied lookup, a timer).
  await require("node:dns").promises.lookup("example.invalid").catch(() => {});
  await new Promise((resolve) => setTimeout(resolve, 1));
  // Ordinary use still works.
  const add = function (a, b) { return this.base + a + b; };
  const works = [add.call({ base: 1 }, 2, 3), add.apply({ base: 1 }, [2, 3]), add.bind({ base: 1 }, 2)(3)];
  // Assigning these names on an ordinary function still gives it an own
  // property (lodash: `lodash.bind = bind`), in sloppy and strict code,
  // without touching other functions.
  const sloppy = new Function("var lib = function () {}; lib.bind = 1; lib.call = 2; lib.apply = 3; return [lib.bind, lib.call, lib.apply, Object.keys(lib).join()];")();
  const strict = (() => {
    "use strict";
    const lib = function () {};
    const ownBind = () => "own";
    lib.bind = ownBind;
    return [lib.bind === ownBind, lib.bind(), Object.keys(lib).join(), typeof (() => {}).bind, (function () {}).bind === Function.prototype.bind];
  })();
  // A frozen function ignores the assignment (sloppy code), as for any
  // property; a polluted Object.prototype.get does not break it.
  const frozen = new Function("var f = Object.freeze(function () {}); f.bind = 1; return f.bind === Function.prototype.bind;")();
  Object.defineProperty(Object.prototype, "get", { value: () => 1, configurable: true, writable: true });
  let polluted;
  try {
    const f = function () {};
    f.bind = 2;
    polluted = f.bind;
  } catch (error) {
    polluted = error.name;
  } finally {
    delete Object.prototype.get;
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify({ attempts, captured, works, sloppy, strict, frozen, polluted }));
};
