// NextRS bootstrap, part 6: node:dns and node:dns/promises, `lookup` only.
//
// `dns.lookup` resolves through the same bounded resolver the sockets use,
// and only names the network policy lists (any scheme, any port), so a
// lookup cannot carry data to arbitrary domains. Every address in the
// answer is checked as for a connect: one disallowed address refuses the
// whole answer. The rest of the module (`resolve*`, `reverse`,
// `lookupService`, `Resolver`, `setServers`) needs a DNS protocol client
// NextRS does not ship: it keeps Node's shape and throws
// NextRSUnsupportedError.
"use strict";

((globalThis) => {
  // Compiled on first use (02_node.js lazyBuiltin) as a function of the
  // runtime internals, which are no longer reachable from globalThis then.
  const internal = nextrsInternal;
  const { ops, registerBuiltin, nodeError, partialModule } = internal;
  const { isIP } = internal.net;

  // libuv's getaddrinfo error names, as Node exposes them on the module.
  const CODES = {
    NODATA: "ENODATA",
    FORMERR: "EFORMERR",
    SERVFAIL: "ESERVFAIL",
    NOTFOUND: "ENOTFOUND",
    NOTIMP: "ENOTIMP",
    REFUSED: "EREFUSED",
    BADQUERY: "EBADQUERY",
    BADNAME: "EBADNAME",
    BADFAMILY: "EBADFAMILY",
    BADRESP: "EBADRESP",
    CONNREFUSED: "ECONNREFUSED",
    TIMEOUT: "ETIMEOUT",
    EOF: "EOF",
    FILE: "EFILE",
    NOMEM: "ENOMEM",
    DESTRUCTION: "EDESTRUCTION",
    BADSTR: "EBADSTR",
    BADFLAGS: "EBADFLAGS",
    NONAME: "ENONAME",
    BADHINTS: "EBADHINTS",
    NOTINITIALIZED: "ENOTINITIALIZED",
    LOADIPHLPAPI: "ELOADIPHLPAPI",
    ADDRGETNETWORKPARAMS: "EADDRGETNETWORKPARAMS",
    CANCELLED: "ECANCELLED",
  };
  const ERRNO = { ENOTFOUND: -3008, EAI_AGAIN: -3001, ETIMEDOUT: -110, ECANCELED: -125 };

  function typeError(message, code) {
    return nodeError(message, { code, name: "TypeError" });
  }

  // "CODE: getaddrinfo CODE host" from the op, rebuilt as Node's error.
  function lookupError(raw, hostname) {
    const text = String(raw?.message ?? raw);
    const match = /^([A-Z][A-Z0-9_]+): ([\s\S]*)$/.exec(text);
    const code = match ? match[1] : "EAI_AGAIN";
    const error = nodeError(match ? match[2] : text, { code, syscall: "getaddrinfo", hostname });
    if (code in ERRNO) error.errno = ERRNO[code];
    return error;
  }

  // Node 22: 0, 4, 6, 'IPv4', 'IPv6'.
  function normalizeFamily(family) {
    if (family === undefined || family === null || family === 0) return 0;
    if (family === 4 || family === "IPv4") return 4;
    if (family === 6 || family === "IPv6") return 6;
    throw nodeError(`The argument 'family' must be one of: 0, 4, 6. Received ${String(family)}`, { code: "ERR_INVALID_ARG_VALUE", name: "TypeError" });
  }

  let defaultOrder = "verbatim";
  const ORDERS = new Set(["ipv4first", "ipv6first", "verbatim"]);

  function order(addresses, how) {
    if (how === "ipv4first") return [...addresses.filter((a) => a.family === 4), ...addresses.filter((a) => a.family === 6)];
    if (how === "ipv6first") return [...addresses.filter((a) => a.family === 6), ...addresses.filter((a) => a.family === 4)];
    return addresses;
  }

  const ignoredOnce = new Set();
  function ignoredOption(name, detail) {
    if (ignoredOnce.has(name)) return;
    ignoredOnce.add(name);
    ops.op_nextrs_diagnostic("ignored-option", `node:dns lookup option '${name}' is ignored: ${detail}`);
  }

  function parseOptions(options) {
    if (typeof options === "number") options = { family: options };
    if (options === undefined || options === null) options = {};
    if (typeof options !== "object") {
      throw typeError(`The "options" argument must be one of type integer or object. Received ${typeof options}`, "ERR_INVALID_ARG_TYPE");
    }
    const family = normalizeFamily(options.family);
    if (options.all !== undefined && typeof options.all !== "boolean") {
      throw typeError(`The "options.all" property must be of type boolean. Received ${typeof options.all}`, "ERR_INVALID_ARG_TYPE");
    }
    const all = options.all === true;
    let how = defaultOrder;
    if (options.order !== undefined) {
      if (!ORDERS.has(options.order)) {
        throw nodeError(`The argument 'options.order' must be one of: 'ipv4first', 'ipv6first', 'verbatim'. Received ${String(options.order)}`, { code: "ERR_INVALID_ARG_VALUE", name: "TypeError" });
      }
      how = options.order;
    } else if (options.verbatim !== undefined) {
      how = options.verbatim ? "verbatim" : "ipv4first";
    }
    if (options.hints !== undefined && options.hints !== 0) ignoredOption("hints", "resolver hints are not configurable");
    return { family, all, how };
  }

  // Resolves to [{ address, family }] (the whole answer, policy-checked).
  async function resolve(hostname, { family, how }) {
    if (typeof hostname !== "string") {
      throw typeError(`The "hostname" argument must be of type string. Received ${typeof hostname}`, "ERR_INVALID_ARG_TYPE");
    }
    if (hostname === "") return null;
    const literal = isIP(hostname);
    if (literal) {
      // Node answers a literal without a query (and without checking its
      // family against `family`, which it ignores for literals).
      return [{ address: hostname, family: literal }];
    }
    let answer;
    try {
      answer = await ops.op_nextrs_dns_lookup(hostname, family);
    } catch (error) {
      throw lookupError(error, hostname);
    }
    return order(answer, how);
  }

  function lookup(hostname, options, callback) {
    if (typeof options === "function") {
      callback = options;
      options = {};
    }
    if (typeof callback !== "function") {
      throw typeError(`The "callback" argument must be of type function. Received ${typeof callback}`, "ERR_INVALID_ARG_TYPE");
    }
    if (hostname && typeof hostname !== "string") {
      throw typeError(`The "hostname" argument must be of type string. Received ${typeof hostname}`, "ERR_INVALID_ARG_TYPE");
    }
    const parsed = parseOptions(options);
    if (!hostname) {
      // Node: a falsy hostname answers null (or [] with `all`) without a query.
      process.nextTick(() => (parsed.all ? callback(null, []) : callback(null, null, parsed.family === 6 ? 6 : 4)));
      return {};
    }
    // The callback runs in the caller's async context (Node's request wrap
    // is created at call time), from a tick of its own so an exception in
    // it is the caller's uncaught exception, not a rejected promise.
    resolve(hostname, parsed).then(
      (answer) => process.nextTick(() => (parsed.all ? callback(null, answer) : callback(null, answer[0].address, answer[0].family))),
      (error) => process.nextTick(() => callback(error)),
    );
    // Node returns its request wrap; nothing of it is meaningful here.
    return {};
  }

  // Validates synchronously (Node throws before returning a promise).
  function lookupPromise(hostname, options) {
    const parsed = parseOptions(options);
    if (hostname !== undefined && hostname !== null && typeof hostname !== "string") {
      throw typeError(`The "hostname" argument must be of type string. Received ${typeof hostname}`, "ERR_INVALID_ARG_TYPE");
    }
    if (!hostname) return Promise.resolve(parsed.all ? [] : { address: null, family: parsed.family === 6 ? 6 : 4 });
    return resolve(hostname, parsed).then((answer) => (parsed.all ? answer : answer[0]));
  }

  function setDefaultResultOrder(value) {
    if (!ORDERS.has(value)) {
      throw nodeError(`The argument 'order' must be one of: 'ipv4first', 'ipv6first', 'verbatim'. Received ${String(value)}`, { code: "ERR_INVALID_ARG_VALUE", name: "TypeError" });
    }
    defaultOrder = value;
  }

  const promises = {
    lookup: lookupPromise,
    getDefaultResultOrder: () => defaultOrder,
    setDefaultResultOrder,
    // The resolver's servers are the host's; not exposed.
    getServers: () => [],
  };
  // One object for dns.promises and require("node:dns/promises"), as in Node.
  const promisesModule = partialModule("dns/promises", promises);
  const dns = {
    lookup,
    getDefaultResultOrder: () => defaultOrder,
    setDefaultResultOrder,
    getServers: () => [],
    promises: promisesModule,
    ...CODES,
    // getaddrinfo's AI_* flags on Linux, as Node exposes them.
    ADDRCONFIG: 32,
    V4MAPPED: 8,
    ALL: 16,
  };
  registerBuiltin("dns", () => partialModule("dns", dns));
  registerBuiltin("dns/promises", () => promisesModule);
})(globalThis);
