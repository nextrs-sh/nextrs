// node:diagnostics_channel, node:constants, buffer.constants, node:os host
// values, and the Node.js shape of modules NextRS does not implement.
const dc = require("node:diagnostics_channel");
const { AsyncLocalStorage } = require("node:async_hooks");

const code = (fn) => {
  try {
    fn();
    return "no error";
  } catch (error) {
    return error.code ?? error.name;
  }
};

exports.handler = async (req, res) => {
  const out = {};

  // --- diagnostics_channel -------------------------------------------
  const ch = dc.channel("nextrs:test");
  out.sameChannel = dc.channel("nextrs:test") === ch && ch instanceof dc.Channel;
  out.before = [ch.hasSubscribers, dc.hasSubscribers("nextrs:test")];
  const seen = [];
  const sub = (message, name) => seen.push([message, name]);
  dc.subscribe("nextrs:test", sub);
  out.after = [ch.hasSubscribers, dc.hasSubscribers("nextrs:test")];
  ch.publish({ n: 1 });
  out.seen = seen;
  out.unsubscribed = [dc.unsubscribe("nextrs:test", sub), ch.unsubscribe(sub), ch.hasSubscribers];
  out.badSubscriber = code(() => ch.subscribe("not a function"));
  out.badName = code(() => dc.channel(42));

  // A subscriber that throws does not stop the others or the publisher;
  // its error is reported asynchronously (as an uncaught exception).
  const second = [];
  const thrower = () => {
    throw new Error("subscriber");
  };
  ch.subscribe(thrower);
  ch.subscribe((m) => second.push(m));
  const caught = new Promise((resolve) => process.once("uncaughtException", (error) => resolve(error.message)));
  ch.publish("x");
  out.afterThrow = second;
  out.reported = await caught;
  ch.unsubscribe(thrower);

  // Stores: runStores enters each bound store with the (transformed)
  // message for the duration of fn.
  const als = new AsyncLocalStorage();
  const stored = dc.channel("nextrs:stores");
  stored.bindStore(als, (message) => ({ wrapped: message }));
  out.inStore = stored.runStores("m", () => als.getStore());
  out.outsideStore = als.getStore() ?? null;
  out.unbound = [stored.unbindStore(als), stored.unbindStore(als)];

  // Tracing channels.
  const tc = dc.tracingChannel("nextrs:trace");
  out.traceNames = ["start", "end", "asyncStart", "asyncEnd", "error"].map((e) => tc[e].name);
  out.noSubscribersSync = tc.traceSync((a, b) => a + b, {}, null, 2, 3);
  const events = [];
  const handlers = Object.fromEntries(
    ["start", "end", "asyncStart", "asyncEnd", "error"].map((e) => [e, (ctx) => events.push([e, ctx.result ?? ctx.error?.message ?? null])]),
  );
  tc.subscribe(handlers);
  out.sync = tc.traceSync((a, b) => a + b, {}, null, 2, 3);
  out.syncError = code(() => tc.traceSync(() => {
    throw Object.assign(new Error("sync boom"), { code: "E_SYNC" });
  }));
  out.promise = await tc.tracePromise(async (x) => x * 2, {}, null, 21);
  out.promiseError = await tc.tracePromise(async () => {
    throw new Error("async boom");
  }).catch((error) => error.message);
  out.callback = await new Promise((resolve) =>
    tc.traceCallback((x, cb) => setTimeout(() => cb(null, x + 1), 1), -1, {}, null, 9, (err, value) => resolve(value)),
  );
  out.traceEvents = events;
  out.unsubscribedTrace = tc.unsubscribe(handlers);
  out.traceHasSubscribers = tc.hasSubscribers;

  // --- constants, buffer.constants -------------------------------------
  const constants = require("node:constants");
  out.constants = [constants.ENOENT, constants.SIGTERM, constants.O_RDONLY, typeof constants.ENOENT];
  const buffer = require("node:buffer");
  out.bufferConstants = [typeof buffer.constants.MAX_LENGTH, buffer.constants.MAX_STRING_LENGTH];

  // --- os ----------------------------------------------------------------
  const os = require("node:os");
  const cpus = os.cpus();
  out.os = {
    hostname: typeof os.hostname() === "string" && os.hostname().length > 0,
    release: /^\d+\.\d+/.test(os.release()),
    homedir: os.homedir().startsWith("/"),
    cpus: cpus.length > 0 && typeof cpus[0].model === "string" && typeof cpus[0].times.idle === "number",
    signals: os.constants.signals.SIGKILL,
    errno: os.constants.errno.ENOENT,
    totalmem: code(() => os.totalmem()),
    unknown: os.notAThing ?? null,
  };
  // A host path is a value, not a permission.
  out.homedirRead = code(() => require("node:fs").readdirSync(os.homedir()));

  // --- modules NextRS does not implement: Node's shape ------------------
  const http = require("node:http");
  const net = require("node:net");
  const dns = require("node:dns");
  out.shaped = {
    httpRequestType: typeof http.request,
    httpHasRequest: "request" in http,
    httpStatus: http.STATUS_CODES?.[404] ?? null,
    httpMethods: Array.isArray(http.METHODS) && http.METHODS.includes("GET"),
    httpUnknown: http.definitelyNotAMember ?? null,
    httpUnknownIn: "definitelyNotAMember" in http,
    httpRequestCall: code(() => http.request("http://example.com")),
    // node:net is implemented: connecting fails asynchronously (here the
    // policy denies it; tests/sockets.rs covers the socket itself).
    netConnect: code(() => net.connect(5432, "127.0.0.1").on("error", () => {}).destroy()),
    netSocket: code(() => new net.Socket()),
    netServer: code(() => net.createServer()),
    dnsNodata: dns.NODATA,
    dnsPromisesLookup: typeof dns.promises?.lookup,
    // node:tls is implemented; its bundled roots are trust anchors, so
    // rootCertificates is an empty list rather than Node's PEM list.
    tlsRootCertificates: code(() => require("node:tls").rootCertificates),
    tlsRootCount: require("node:tls").rootCertificates.length,
    tlsServer: code(() => require("node:tls").createServer()),
    keys: Object.keys(http).includes("createServer"),
  };
  const assert = require("node:assert");
  out.assert = [typeof assert, code(() => assert(true)), typeof assert.deepStrictEqual, code(() => assert.ok(1))];
  out.sys = require("node:sys") === require("node:util");
  out.console = require("node:console").log === console.log;

  // worker_threads.markAsUncloneable: cloning a marked object, alone or
  // nested, or posting it, throws DataCloneError, as in Node 22.
  const { markAsUncloneable } = require("node:worker_threads");
  const marked = { a: 1 };
  markAsUncloneable(marked);
  const cloneError = (fn) => {
    try {
      fn();
      return "cloned";
    } catch (error) {
      return `${error.name}:${error instanceof DOMException}`;
    }
  };
  const { port1, port2 } = new MessageChannel();
  out.uncloneable = {
    clone: cloneError(() => structuredClone(marked)),
    nested: cloneError(() => structuredClone({ inner: [marked] })),
    post: cloneError(() => port1.postMessage(marked)),
    transfer: cloneError(() => port1.postMessage(1, [marked])),
    unmarked: cloneError(() => structuredClone({ a: 1 })),
    keys: Object.keys(marked),
    json: JSON.stringify(marked),
    spread: cloneError(() => structuredClone({ ...marked })),
    primitives: [markAsUncloneable(1), markAsUncloneable(null), markAsUncloneable("x")],
    twice: cloneError(() => {
      markAsUncloneable(marked);
      structuredClone(marked);
    }),
    // Marking a prototype affects no object inheriting from it (Node).
    prototypes: cloneError(() => {
      class Thing {}
      markAsUncloneable(Thing.prototype);
      markAsUncloneable(Object.prototype);
      structuredClone({ a: 1 });
      structuredClone(new Thing());
    }),
  };
  port1.close();
  port2.close();

  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
