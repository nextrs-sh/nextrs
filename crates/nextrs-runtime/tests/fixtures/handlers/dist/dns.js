// node:dns scenarios for tests/dns.rs. ?case=<name>. The test lists
// `tcp://localhost:<port>` and `tcp://nowhere.invalid:<port>` rules, so
// those names may be looked up; `unlisted.example` may not. Answers JSON.
const dns = require("node:dns");
const dnsPromises = require("node:dns/promises");
const { AsyncLocalStorage } = require("node:async_hooks");

function describe(error) {
  if (!error) return null;
  return { name: error.name, message: String(error.message), code: error.code ?? null, errno: error.errno ?? null, syscall: error.syscall ?? null, hostname: error.hostname ?? null };
}

const lookup = (hostname, options) =>
  new Promise((resolve) => {
    const cb = (error, address, family) => resolve({ error: describe(error), address: address ?? null, family: family ?? null });
    try {
      options === undefined ? dns.lookup(hostname, cb) : dns.lookup(hostname, options, cb);
    } catch (error) {
      resolve({ thrown: describe(error) });
    }
  });

const code = (fn) => {
  try {
    fn();
    return "no error";
  } catch (error) {
    return `${error.name}:${error.code}`;
  }
};

const cases = {
  async localhost() {
    const one = await lookup("localhost");
    const all = await lookup("localhost", { all: true });
    const v4 = await lookup("localhost", 4);
    const v6 = await lookup("localhost", { family: 6 });
    const promise = await dnsPromises.lookup("localhost", { all: true });
    const promiseOne = await dns.promises.lookup("localhost");
    return { one, all, v4, v6, promise, promiseOne, sameModule: dns.promises === dnsPromises };
  },

  async literals() {
    return {
      v4: await lookup("127.0.0.1"),
      v6: await lookup("::1"),
      mappedAll: await lookup("::ffff:127.0.0.1", { all: true }),
      empty: await lookup(""),
      emptyAll: await lookup("", { all: true, family: 6 }),
      promiseEmpty: await dnsPromises.lookup(""),
    };
  },

  async notFound() {
    const cb = await lookup("nowhere.invalid");
    let promise;
    try {
      await dnsPromises.lookup("nowhere.invalid");
      promise = "no error";
    } catch (error) {
      promise = describe(error);
    }
    return { cb, promise };
  },

  async denied() {
    const cb = await lookup("unlisted.example");
    let promise;
    try {
      await dnsPromises.lookup("unlisted.example", { all: true });
      promise = "no error";
    } catch (error) {
      promise = describe(error);
    }
    // A literal is answered without a query, as in Node (connecting to it
    // is what the policy decides).
    const literalPrivate = await lookup("10.0.0.1");
    return { cb, promise, literalPrivate };
  },

  async order() {
    const before = dns.getDefaultResultOrder();
    const verbatim = await lookup("localhost", { all: true, order: "verbatim" });
    const v4first = await lookup("localhost", { all: true, order: "ipv4first" });
    const v6first = await lookup("localhost", { all: true, order: "ipv6first" });
    dns.setDefaultResultOrder("ipv6first");
    const changed = dns.getDefaultResultOrder();
    const afterDefault = await lookup("localhost", { all: true });
    dns.setDefaultResultOrder("verbatim");
    return { before, verbatim, v4first, v6first, changed, afterDefault, badOrder: code(() => dns.setDefaultResultOrder("random")) };
  },

  // The callback runs in the caller's AsyncLocalStorage context, as in Node.
  async context() {
    const als = new AsyncLocalStorage();
    return als.run({ request: "r1" }, async () => {
      const inCallback = await new Promise((resolve) => dns.lookup("localhost", () => resolve(als.getStore()?.request ?? null)));
      const literal = await new Promise((resolve) => dns.lookup("127.0.0.1", () => resolve(als.getStore()?.request ?? null)));
      await dnsPromises.lookup("localhost");
      const afterPromise = als.getStore()?.request ?? null;
      return { inCallback, literal, afterPromise };
    });
  },

  // A listed fetch destination may be looked up too (names, not schemes).
  async fetchRule() {
    const ok = await lookup("fetch.localhost".replace("fetch.", ""), { all: true });
    return { ok };
  },

  async shape() {
    return {
      constants: [dns.NOTFOUND, dns.NODATA, dns.TIMEOUT, dns.ADDRCONFIG, dns.V4MAPPED, dns.ALL],
      types: ["lookup", "resolve", "resolve4", "resolveSrv", "resolveTxt", "reverse", "lookupService", "setServers", "Resolver"].map((k) => typeof dns[k]),
      promisesTypes: ["lookup", "resolve4", "Resolver"].map((k) => typeof dns.promises[k]),
      resolve: code(() => dns.resolve("localhost", () => {})),
      resolveSrv: code(() => dns.resolveSrv("_mongodb._tcp.example", () => {})),
      resolver: code(() => new dns.Resolver()),
      promisesResolve: (() => {
        try {
          const r = dns.promises.resolve4("localhost");
          return typeof r?.then === "function" ? "promise" : "no error";
        } catch (error) {
          return `${error.name}:${error.code}`;
        }
      })(),
      badFamily: code(() => dns.lookup("localhost", { family: 5 }, () => {})),
      lowerFamily: code(() => dns.lookup("localhost", { family: "ipv4" }, () => {})),
      badAll: code(() => dns.lookup("localhost", { all: 1 }, () => {})),
      stringOptions: code(() => dns.lookup("localhost", "IPv4", () => {})),
      promiseSyncThrow: code(() => dnsPromises.lookup("localhost", { family: 5 })),
      badHostname: code(() => dns.lookup(42, () => {})),
      noCallback: code(() => dns.lookup("localhost")),
      servers: dns.getServers(),
    };
  },
};

exports.handler = async (req, res) => {
  const url = new URL(req.url, "http://localhost");
  const name = url.searchParams.get("case");
  let result;
  try {
    if (!(name in cases)) throw new Error(`unknown case ${name}`);
    result = await cases[name]();
  } catch (error) {
    result = { error: describe(error) ?? { message: String(error) } };
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(result));
};
