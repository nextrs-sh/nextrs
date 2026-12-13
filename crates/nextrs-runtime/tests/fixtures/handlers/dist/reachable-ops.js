// Walks everything application code can reach from the global object and
// from every built-in module (which also loads the lazily compiled ones:
// net, tls, dns, assert) and reports any runtime op it finds. deno_core's
// ops are functions named `op_*`; none may be reachable.
const Module = require("node:module");

exports.handler = (req, res) => {
  const roots = [["globalThis", globalThis]];
  const loaded = [];
  for (const name of Module.builtinModules) {
    try {
      roots.push([`node:${name}`, require(`node:${name}`)]);
      loaded.push(name);
    } catch (error) {
      loaded.push(`${name}!${error.code ?? error.name}`);
    }
  }
  const seen = new Set();
  const found = [];
  const queue = [];
  const visit = (value, path) => {
    if ((typeof value !== "object" && typeof value !== "function") || value === null) return;
    if (seen.has(value)) return;
    seen.add(value);
    queue.push([value, path]);
  };
  for (const [name, value] of roots) visit(value, name);
  let getters = 0;
  while (queue.length > 0 && seen.size < 500000) {
    const [object, path] = queue.shift();
    if (typeof object === "function" && /^op_/.test(object.name)) {
      found.push(`${path} (${object.name})`);
    }
    let keys;
    try {
      keys = Reflect.ownKeys(object);
    } catch {
      continue;
    }
    for (const key of keys) {
      const label = `${path}.${String(key)}`;
      if (typeof key === "string" && /^op_/.test(key)) found.push(label);
      let descriptor;
      try {
        descriptor = Reflect.getOwnPropertyDescriptor(object, key);
      } catch {
        continue;
      }
      if (!descriptor) continue;
      if ("value" in descriptor) {
        visit(descriptor.value, label);
      } else {
        visit(descriptor.get, `${label}<get>`);
        visit(descriptor.set, `${label}<set>`);
        // What a getter hands out is reachable too (process.stdout, ...).
        try {
          getters++;
          visit(descriptor.get?.call(object), label);
        } catch {
          // A getter that needs another receiver (prototype accessors).
        }
      }
    }
    try {
      visit(Reflect.getPrototypeOf(object), `${path}.__proto__`);
    } catch {
      // A revoked proxy.
    }
  }
  res.setHeader("content-type", "application/json");
  res.end(
    JSON.stringify({
      bootstrap: typeof globalThis.__bootstrap,
      deno: typeof globalThis.Deno,
      found: found.slice(0, 50),
      foundCount: found.length,
      visited: seen.size,
      getters,
      loaded,
      net: typeof require("node:net").Socket,
      tls: typeof require("node:tls").connect,
      dns: typeof require("node:dns").lookup,
      assert: (() => {
        try {
          require("node:assert").strictEqual(1, 2);
          return "no-throw";
        } catch (error) {
          return error.code;
        }
      })(),
    }),
  );
};
