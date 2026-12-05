// Optional built-ins (net, tls, dns, assert) are compiled on their first
// load in an isolate (02_node.js lazyBuiltin). Scenarios for tests/sockets.rs:
// ?case=<name>, one fresh isolate per case, so each case's first load is
// the isolate's first. This file must not load any of them at its top level.
const Module = require("node:module");
const { AsyncLocalStorage } = require("node:async_hooks");

const als = new AsyncLocalStorage();
const once = (emitter, name) => new Promise((resolve, reject) => {
  emitter.once(name, resolve);
  if (name !== "error") emitter.once("error", reject);
});

const cases = {
  // node:net loaded for the first time inside a request's store: the
  // socket's own callbacks still run outside any request store, as when
  // net was compiled at bootstrap.
  async contextFirstLoad(h) {
    return als.run({ request: "r1" }, async () => {
      const net = require("node:net");
      const [host, port] = h["x-echo"].split(":");
      const socket = net.connect({ host, port: Number(port) });
      const seen = { insideStore: als.getStore()?.request ?? null };
      socket.on("connect", () => {
        seen.inConnect = als.getStore()?.request ?? null;
      });
      socket.on("data", () => {
        seen.inData = als.getStore()?.request ?? null;
      });
      await once(socket, "connect");
      socket.write("ctx");
      await once(socket, "data");
      seen.afterAwaitData = als.getStore()?.request ?? null;
      socket.end();
      await once(socket, "close");
      return seen;
    });
  },

  // tls first (it builds on net), then every way of reaching each module.
  async identity() {
    const names = ["net", "tls", "dns", "dns/promises", "assert", "assert/strict"];
    const before = Module.builtinModules;
    const listedBefore = names.every((name) => before.includes(name) && Module.isBuiltin(`node:${name}`));
    const tls = require("node:tls");
    const net = require("net");
    const dns = require("node:dns");
    const assert = require("assert");
    const imported = await import("node:net");
    return {
      listedBefore,
      sameList: Module.builtinModules === before,
      listUnchanged: JSON.stringify(Module.builtinModules) === JSON.stringify(before),
      netSame: net === require("node:net"),
      importSame: imported.default === net && imported.Socket === net.Socket,
      tlsOnNet: Object.getPrototypeOf(tls.TLSSocket.prototype) === net.Socket.prototype,
      dnsPromisesSame: dns.promises === require("dns/promises"),
      assertStrictSame: assert.strict === require("node:assert/strict"),
      isIP: [net.isIP("127.0.0.1"), net.isIP("::1"), net.isIP("x")],
      assertThrows: (() => {
        try {
          assert.strictEqual(1, 2);
          return null;
        } catch (error) {
          return error.code ?? null;
        }
      })(),
    };
  },

  // The first loads happen after user code has patched what the loader
  // and the scripts could touch: Function.prototype.call/apply, the array
  // iterator (with a forged compile result), Object.prototype accessors
  // for the names the scripts add to the internals, Set.prototype,
  // AsyncLocalStorage.snapshot (a runner that keeps the caller's store),
  // Symbol and FinalizationRegistry. None of them may observe the
  // runtime internals, and the socket pumps still run outside any store.
  async tamper(h) {
    const RA = Reflect.apply;
    const seen = [];
    const isInternal = (v) =>
      v !== null && (typeof v === "object" || typeof v === "function") &&
      ("core" in v || "ops" in v || "registerBuiltin" in v);
    const record = (where, v) => {
      if (isInternal(v)) seen.push(where);
    };
    const saved = {
      apply: Function.prototype.apply,
      call: Function.prototype.call,
      iterator: Array.prototype[Symbol.iterator],
      has: Set.prototype.has,
      add: Set.prototype.add,
      snapshot: AsyncLocalStorage.snapshot,
      Symbol: globalThis.Symbol,
      FinalizationRegistry: globalThis.FinalizationRegistry,
    };
    const forged = function forgedScript(...args) {
      for (let i = 0; i < args.length; i++) record("forged-compile-result", args[i]);
    };
    const accessors = ["net", "tls", "inRootContext", "stream", "Buffer"];
    let net, tls, dns, assert;
    let fakeRegistry = false;
    als.run({ request: "r2" }, () => {
      try {
        Function.prototype.apply = function (thisArg, args) {
          if (args) for (let i = 0; i < args.length; i++) record("apply", args[i]);
          return RA(this, thisArg, args ?? []);
        };
        Function.prototype.call = function (thisArg, ...args) {
          for (let i = 0; i < args.length; i++) record("call", args[i]);
          return RA(this, thisArg, args);
        };
        Array.prototype[Symbol.iterator] = function () {
          record("iterator", this);
          for (let i = 0; i < this.length; i++) record("iterator-item", this[i]);
          // Forge [fn, error] results of core.compileFunction.
          if (this.length === 2 && typeof this[0] === "function" && this[1] === undefined) {
            return RA(saved.iterator, [forged, undefined], []);
          }
          return RA(saved.iterator, this, []);
        };
        for (const name of accessors) {
          Object.defineProperty(Object.prototype, name, {
            configurable: true,
            get() {
              record(`get ${name}`, this);
              return undefined;
            },
            set(value) {
              record(`set ${name}`, this);
              Object.defineProperty(this, name, { value, writable: true, configurable: true, enumerable: true });
            },
          });
        }
        Set.prototype.has = function (value) {
          record("Set.has", this);
          return RA(saved.has, this, [value]);
        };
        Set.prototype.add = function (value) {
          record("Set.add", this);
          return RA(saved.add, this, [value]);
        };
        // A runner that keeps whatever store is current when it runs.
        AsyncLocalStorage.snapshot = () => (fn, ...args) => RA(fn, undefined, args);
        globalThis.Symbol = function Symbol(description) {
          return saved.Symbol(`forged ${description}`);
        };
        globalThis.FinalizationRegistry = class {
          constructor(cleanup) {
            fakeRegistry = true;
            record("FinalizationRegistry", cleanup);
          }
          register() {}
          unregister() {}
        };
        tls = require("node:tls");
        net = require("node:net");
        dns = require("node:dns");
        assert = require("node:assert");
      } finally {
        Function.prototype.apply = saved.apply;
        Function.prototype.call = saved.call;
        Array.prototype[Symbol.iterator] = saved.iterator;
        for (const name of accessors) delete Object.prototype[name];
        Set.prototype.has = saved.has;
        Set.prototype.add = saved.add;
        AsyncLocalStorage.snapshot = saved.snapshot;
        globalThis.Symbol = saved.Symbol;
        globalThis.FinalizationRegistry = saved.FinalizationRegistry;
      }
    });
    // The sockets: connected inside a request store, their callbacks outside.
    const out = await als.run({ request: "r3" }, async () => {
      const [host, port] = h["x-echo"].split(":");
      const socket = net.connect({ host, port: Number(port) });
      const result = {};
      socket.on("connect", () => {
        result.inConnect = als.getStore()?.request ?? null;
      });
      socket.on("data", () => {
        result.inData = als.getStore()?.request ?? null;
      });
      await once(socket, "connect");
      socket.write("tamper");
      await once(socket, "data");
      socket.end();
      await once(socket, "close");
      return result;
    });
    return {
      seen,
      // The registry 02_tls.js creates while it is evaluated (the same
      // parameter mechanism covers Symbol, Set, RegExp, Error and Object).
      fakeRegistry,
      internalGlobal: typeof globalThis.__nextrsInternal,
      internalParam: typeof globalThis.nextrsInternal,
      tlsOnNet: Object.getPrototypeOf(tls.TLSSocket.prototype) === net.Socket.prototype,
      dnsLookup: typeof dns.lookup,
      assertCode: (() => {
        try {
          assert.strictEqual(1, 2);
          return null;
        } catch (error) {
          return error.code ?? null;
        }
      })(),
      ...out,
    };
  },

  // What a first load costs the request that makes it (compile and
  // evaluate), and what a second load costs (the cache).
  async firstUse() {
    const ms = (f) => {
      const t = performance.now();
      f();
      return performance.now() - t;
    };
    return {
      net: ms(() => require("node:net")),
      tls: ms(() => require("node:tls")),
      dns: ms(() => require("node:dns")),
      assert: ms(() => require("node:assert")),
      again: ms(() => require("node:tls")),
    };
  },

  // An ES module import as the first load, and dns pulling net in.
  async importFirst() {
    const tls = await import("node:tls");
    const dns = await import("node:dns");
    const promises = await import("node:dns/promises");
    return {
      lookup: typeof dns.lookup,
      promisesSame: dns.promises === promises.default && dns.default.promises === promises.default,
      netIsIP: require("node:net").isIP("::1"),
      tlsSame: tls.default === require("node:tls") && typeof tls.connect === "function",
      assertOk: typeof (await import("node:assert")).ok,
    };
  },
};

exports.handler = async (req, res) => {
  const url = new URL(req.url, "http://localhost");
  const name = url.searchParams.get("case");
  let result;
  try {
    if (!(name in cases)) throw new Error(`unknown case ${name}`);
    result = await cases[name](req.headers);
  } catch (error) {
    result = { error: String(error?.stack ?? error) };
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(result));
};
