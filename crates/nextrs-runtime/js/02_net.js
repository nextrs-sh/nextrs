// NextRS bootstrap, part 4: node:net, outbound TCP client sockets for
// database and Redis clients, over the socket ops of sockets.rs.
//
// `net.Socket` is a readable-stream Duplex (the vendored Node streams) over
// one Rust socket id. Events, ordering and error shapes follow Node 22:
// `connect`, `ready`, `data`, `end`, `finish`, `close(hadError)`, `error`,
// `timeout`, `drain`. What is not here is refused loudly, never faked:
// listening servers, IPC (`path`), existing descriptors (`fd`), local
// address binding, and `BlockList`/`SocketAddress` keep Node's shape and
// throw NextRSUnsupportedError.
//
// Sockets are not tied to a request. Their read pump runs in the empty
// async context, so a pooled connection never retains the request store of
// the request that created it (Node would keep the creation context).
"use strict";

((globalThis) => {
  // Compiled on first use (02_node.js lazyBuiltin) as a function of the
  // runtime internals, which are no longer reachable from globalThis then.
  const internal = nextrsInternal;
  const { core, ops, unsupported, registerBuiltin, nodeError, partialModule } = internal;
  const { Duplex } = internal.stream;
  const { Buffer } = internal;

  // Captured at bootstrap, outside any request: the empty frame. Passed in
  // by 02_node.js rather than taken from AsyncLocalStorage.snapshot() here,
  // which user code may have replaced by the time this script runs.
  const inRootContext = nextrsRootContext;

  // --- errors -----------------------------------------------------------
  // libuv's errno values, which Node reports as `error.errno`.
  const ERRNO = {
    ECONNREFUSED: -111,
    ECONNRESET: -104,
    ECONNABORTED: -103,
    ETIMEDOUT: -110,
    EPIPE: -32,
    EHOSTUNREACH: -113,
    ENETUNREACH: -101,
    EHOSTDOWN: -112,
    ENETDOWN: -100,
    EADDRNOTAVAIL: -99,
    EADDRINUSE: -98,
    ENOTCONN: -107,
    EISCONN: -106,
    EACCES: -13,
    EPERM: -1,
    EINVAL: -22,
    EMFILE: -24,
    ENFILE: -23,
    ENOBUFS: -105,
    ENOMEM: -12,
    EBADF: -9,
    ECANCELED: -125,
    EAGAIN: -11,
    EAFNOSUPPORT: -97,
    EPROTO: -71,
    EIO: -5,
    EINTR: -4,
    ENOTFOUND: -3008,
    EAI_AGAIN: -3001,
  };
  const SYSCALLS = new Set(["connect", "read", "write", "shutdown", "getaddrinfo", "setsockopt", "getsockname"]);

  // Op errors arrive as "CODE: message" with Node's message text
  // (`connect ECONNREFUSED 127.0.0.1:5432`). Rebuilt as Node builds them:
  // code, errno, syscall, and address/port or hostname where they apply.
  function socketError(raw, details = {}) {
    const text = String(raw?.message ?? raw);
    const match = /^([A-Z][A-Z0-9_]+): ([\s\S]*)$/.exec(text);
    const code = match ? match[1] : "EIO";
    const message = match ? match[2] : text;
    const error = nodeError(message, { code });
    if (code in ERRNO) error.errno = ERRNO[code];
    const first = message.split(" ", 1)[0];
    const syscall = SYSCALLS.has(first) ? first : details.syscall;
    if (syscall) error.syscall = syscall;
    if (syscall === "getaddrinfo") {
      if (details.address !== undefined) error.hostname = details.address;
    } else if (syscall === "connect" || code === "ERR_NEXTRS_NET_DENIED" || code === "ERR_NEXTRS_NET_LIMIT") {
      if (details.address !== undefined) error.address = details.address;
      if (details.port !== undefined) error.port = details.port;
    }
    return error;
  }

  function typeError(message, code) {
    return nodeError(message, { code, name: "TypeError" });
  }

  function describeReceived(value) {
    if (value === null) return "null";
    if (value === undefined) return "undefined";
    if (typeof value === "string") return `type string ('${value}')`;
    if (typeof value === "number") return `type number (${value})`;
    if (typeof value === "function") return `function ${value.name}`;
    if (typeof value === "object") return `an instance of ${value.constructor?.name ?? "Object"}`;
    return `type ${typeof value} (${String(value)})`;
  }

  // --- isIP ---------------------------------------------------------------
  const V4_OCTET = "(?:25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)";
  const V4 = new RegExp(`^${V4_OCTET}(?:\\.${V4_OCTET}){3}$`);
  const V6_GROUP = /^[0-9a-fA-F]{1,4}$/;

  function isIPv4(input) {
    return typeof input === "string" && V4.test(input);
  }

  // RFC 4291 text forms: up to eight 16-bit groups, one `::` elision, an
  // optional embedded dotted IPv4 tail, an optional `%zone` (as Node accepts).
  function isIPv6(input) {
    if (typeof input !== "string" || input.length === 0) return false;
    let text = input;
    const zone = text.indexOf("%");
    if (zone !== -1) {
      if (zone === text.length - 1) return false;
      text = text.slice(0, zone);
    }
    const halves = text.split("::");
    if (halves.length > 2) return false;
    const parse = (part) => (part === "" ? [] : part.split(":"));
    const head = parse(halves[0]);
    const tail = halves.length === 2 ? parse(halves[1]) : [];
    const groups = [...head, ...tail];
    let count = 0;
    for (let i = 0; i < groups.length; i += 1) {
      const group = groups[i];
      if (i === groups.length - 1 && group.includes(".")) {
        if (!isIPv4(group)) return false;
        count += 2;
      } else if (V6_GROUP.test(group)) {
        count += 1;
      } else {
        return false;
      }
    }
    if (halves.length === 2) return count <= 7;
    return count === 8;
  }

  function isIP(input) {
    if (isIPv4(input)) return 4;
    if (isIPv6(input)) return 6;
    return 0;
  }

  // --- argument handling --------------------------------------------------
  function validatePort(port, name = "Port") {
    if (
      (typeof port !== "number" && typeof port !== "string") ||
      (typeof port === "string" && port.trim().length === 0) ||
      +port !== +port >>> 0 ||
      port > 0xffff
    ) {
      throw nodeError(`${name} should be >= 0 and < 65536. Received ${describeReceived(port)}.`, {
        code: "ERR_SOCKET_BAD_PORT",
        name: "RangeError",
      });
    }
    return +port | 0;
  }

  function isPipeName(value) {
    return typeof value === "string" && Number.isNaN(+value);
  }

  // Node's normalizeArgs: (options[, cb]), (port[, host][, cb]), (path[, cb]).
  function normalizeArgs(args) {
    if (args.length === 0) return { options: {}, cb: null };
    const first = args[0];
    let options;
    if (first !== null && typeof first === "object") {
      options = { ...first };
    } else if (isPipeName(first)) {
      options = { path: first };
    } else {
      options = { port: first };
      if (args.length > 1 && typeof args[1] === "string") options.host = args[1];
    }
    const last = args[args.length - 1];
    return { options, cb: typeof last === "function" ? last : null };
  }

  function normalizeFamily(family) {
    if (family === undefined || family === null || family === 0) return 0;
    if (family === 4 || family === "IPv4" || family === "ipv4") return 4;
    if (family === 6 || family === "IPv6" || family === "ipv6") return 6;
    throw nodeError(`The argument 'options.family' must be one of: 0, 4, 6. Received ${describeReceived(family)}`, {
      code: "ERR_INVALID_ARG_VALUE",
      name: "TypeError",
    });
  }

  const ignoredOnce = new Set();
  function ignoredOption(name, detail) {
    if (ignoredOnce.has(name)) return;
    ignoredOnce.add(name);
    ops.op_nextrs_diagnostic("ignored-option", `node:net connect option '${name}' is ignored: ${detail}`);
  }

  // --- Socket -----------------------------------------------------------
  const STREAM_OPTIONS = ["allowHalfOpen", "readableHighWaterMark", "writableHighWaterMark", "highWaterMark", "signal", "readable", "writable"];

  class Socket extends Duplex {
    // The Rust socket id, or null before `connect`/after close.
    #id = null;
    #reading = false;
    #pendingKeepAlive = null;
    #pendingNoDelay = null;
    #timer = null;
    #hadError = false;
    #peerEnded = false;
    // Set when a TLSSocket took the id over (STARTTLS): this plain socket
    // neither reads nor closes the id any more.
    #handedOver = false;
    // Counts connect() calls, so a continuation of an earlier attempt
    // (destroyed, then reconnected) never touches the current one.
    #attempt = 0;
    // Callbacks waiting for the write queue to empty (node:tls hand-over).
    #writesDone = [];
    connecting = false;
    _host = null;
    remoteAddress = undefined;
    remotePort = undefined;
    remoteFamily = undefined;
    localAddress = undefined;
    localPort = undefined;
    localFamily = undefined;
    bytesRead = 0;
    #bytesWritten = 0;
    timeout = undefined;

    constructor(options = {}) {
      if (typeof options === "number") options = { fd: options };
      if (options !== null && typeof options === "object") {
        if (options.fd !== undefined) unsupported("node:net", "Socket", "sockets over existing file descriptors (fd)");
        if (options.handle !== undefined) unsupported("node:net", "Socket", "sockets over existing handles");
      } else {
        options = {};
      }
      const streamOptions = { autoDestroy: true, emitClose: false, decodeStrings: false };
      for (const key of STREAM_OPTIONS) if (options[key] !== undefined) streamOptions[key] = options[key];
      if (streamOptions.allowHalfOpen === undefined) streamOptions.allowHalfOpen = false;
      super(streamOptions);
      this.allowHalfOpen = streamOptions.allowHalfOpen;
      if (options.noDelay) this.#pendingNoDelay = true;
      if (options.keepAlive) this.#pendingKeepAlive = [true, options.keepAliveInitialDelay | 0];
      if (options.onread !== null && typeof options.onread === "object") {
        ignoredOption("onread", "data is delivered through 'data' events");
      }
      // Reading starts when the stream asks for data; nothing is pulled
      // from the socket while nobody listens (backpressure).
      this.on("end", () => {
        this.#peerEnded = true;
      });
    }

    // --- connection -----------------------------------------------------
    connect(...args) {
      const { options, cb } = normalizeArgs(args);
      if (options.path !== undefined) {
        unsupported("node:net", "connect", `IPC sockets (path '${options.path}') are not supported; only tcp://host:port destinations`);
      }
      // As Node, only a value binds: undici passes `localAddress: null`.
      if (options.localAddress || options.localPort) {
        unsupported("node:net", "connect", "binding a local address or port (localAddress, localPort)");
      }
      if (options.port === undefined) {
        throw typeError('The "options" or "port" or "path" argument must be specified', "ERR_MISSING_ARGS");
      }
      const port = validatePort(options.port);
      const host = options.host === undefined || options.host === null ? "localhost" : options.host;
      if (typeof host !== "string") {
        throw typeError(`The "options.host" property must be of type string. Received ${describeReceived(host)}`, "ERR_INVALID_ARG_TYPE");
      }
      const family = normalizeFamily(options.family);
      if (typeof options.lookup === "function") ignoredOption("lookup", "names are resolved by the NextRS network policy");
      if (options.hints !== undefined) ignoredOption("hints", "resolver hints are not configurable");
      if (options.autoSelectFamily !== undefined || options.autoSelectFamilyAttemptTimeout !== undefined) {
        ignoredOption("autoSelectFamily", "resolved addresses are tried in order");
      }
      if (options.noDelay !== undefined) this.#pendingNoDelay = !!options.noDelay;
      if (options.keepAlive !== undefined) this.#pendingKeepAlive = [!!options.keepAlive, options.keepAliveInitialDelay | 0];
      if (cb !== null) this.once("connect", cb);

      if (this.destroyed) {
        // Node lets a destroyed socket connect again.
        this._undestroy();
        this.#id = null;
        this.#hadError = false;
        this.#peerEnded = false;
        this.#reading = false;
        this.remoteAddress = this.remotePort = this.remoteFamily = undefined;
        this.localAddress = this.localPort = this.localFamily = undefined;
      }
      if (this.#id !== null || this.connecting) {
        throw nodeError("Socket is already connected or connecting", { code: "ERR_SOCKET_CONNECTING" });
      }
      if (options.timeout) this.setTimeout(options.timeout);
      const attempt = ++this.#attempt;
      this.connecting = true;
      this._host = host;
      if (options.signal) {
        const { signal } = options;
        // Node destroys with its own AbortError (code ABORT_ERR) carrying
        // the signal's reason as the cause.
        const onAbort = () => {
          const error = nodeError("The operation was aborted", { code: "ABORT_ERR", name: "AbortError" });
          error.cause = signal.reason;
          this.destroy(error);
        };
        if (signal.aborted) {
          process.nextTick(onAbort);
        } else {
          signal.addEventListener("abort", onAbort, { once: true });
          this.once("close", () => signal.removeEventListener("abort", onAbort));
        }
      }

      // Node reports a failed connect from the event loop, never in the
      // turn that started it: until then the socket is `connecting`, and a
      // client may inspect it and add its 'error' listener a microtask or a
      // tick later (ioredis does both). A connect NextRS refuses at once
      // (not enabled, at the cap, a destination no rule allows) fails in a
      // later turn too, not in a microtask.
      let id;
      try {
        id = ops.op_nextrs_socket_open();
      } catch (error) {
        setImmediate(() => this.#connectFailed(attempt, error, host, port));
        return this;
      }
      this.#id = id;
      const promise = ops.op_nextrs_socket_connect(id, { host, port, family, noDelay: this.#pendingNoDelay === true });
      inRootContext(() => {
        promise.then(
          (info) => this.#connected(attempt, info),
          (error) => setImmediate(() => this.#connectFailed(attempt, error, host, port)),
        );
      });
      return this;
    }

    #connected(attempt, info) {
      if (attempt !== this.#attempt || this.#id === null || this.destroyed) return;
      this.connecting = false;
      this.remoteAddress = info.remoteAddress;
      this.remotePort = info.remotePort;
      this.remoteFamily = info.remoteFamily;
      this.localAddress = info.localAddress;
      this.localPort = info.localPort;
      this.localFamily = info.localAddress.includes(":") ? "IPv6" : "IPv4";
      if (this.#pendingKeepAlive) {
        const [enable, delay] = this.#pendingKeepAlive;
        this.#pendingKeepAlive = null;
        this.#applyKeepAlive(enable, delay);
      }
      this.#pendingNoDelay = null;
      if (this.destroyed) return;
      this.#refreshTimeout();
      this.emit("connect");
      if (this.destroyed) return;
      this.emit("ready");
      // Node reads as soon as it is connected (read(0) fills up to the
      // high-water mark, then waits for a consumer), unless paused.
      if (!this.destroyed && this.readable && !this.isPaused()) this.read(0);
    }

    #connectFailed(attempt, raw, host, port) {
      if (attempt !== this.#attempt || this.destroyed) return;
      this.connecting = false;
      const error = socketError(raw, { syscall: "connect", address: host, port });
      if (this.#id !== null) {
        ops.op_nextrs_socket_close(this.#id, true);
        this.#id = null;
      }
      this.destroy(error);
    }

    // --- reading ----------------------------------------------------------
    _read() {
      if (this.connecting || this.#id === null) {
        // Node waits for the connection; the stream asks again later.
        if (this.connecting) this.once("connect", () => this._read());
        return;
      }
      this.#readOnce();
    }

    #readOnce() {
      if (this.#reading || this.#id === null || this.#handedOver || this.#peerEnded) return;
      this.#reading = true;
      const id = this.#id;
      const promise = ops.op_nextrs_socket_read(id);
      // An idle pooled connection must not hold the event loop open.
      core.unrefOpPromise(promise);
      inRootContext(() => {
        promise.then(
          (chunk) => {
            if (this.#id !== id || this.#handedOver || this.destroyed) return;
            this.#reading = false;
            if (chunk === null) {
              this.#peerEnded = true;
              this.push(null);
              return;
            }
            const data = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
            this.bytesRead += data.length;
            this.#refreshTimeout();
            if (this.push(data)) this.#readOnce();
          },
          (error) => {
            if (this.#id !== id || this.#handedOver || this.destroyed) return;
            this.#reading = false;
            this.destroy(socketError(error, { syscall: "read" }));
          },
        );
      });
    }

    // --- writing ----------------------------------------------------------
    _write(chunk, encoding, cb) {
      if (typeof chunk === "string") chunk = Buffer.from(chunk, encoding);
      this.#writeChunk(chunk, cb);
    }

    _writev(chunks, cb) {
      const buffers = chunks.map(({ chunk, encoding }) => (typeof chunk === "string" ? Buffer.from(chunk, encoding) : chunk));
      this.#writeChunk(buffers.length === 1 ? buffers[0] : Buffer.concat(buffers), cb);
    }

    #writeChunk(chunk, cb) {
      if (this.connecting) {
        // Buffered until connected, as Node buffers writes on a connecting
        // socket; a close before that fails the write, once, and forgets it.
        const onConnect = () => {
          this.off("close", onClose);
          this.#writeChunk(chunk, cb);
        };
        const onClose = () => {
          this.off("connect", onConnect);
          cb(nodeError("Socket closed before the connection was established", { code: "ERR_SOCKET_CLOSED_BEFORE_CONNECTION" }));
        };
        this.once("connect", onConnect);
        this.once("close", onClose);
        return;
      }
      if (this.#id === null || this.#handedOver) {
        cb(nodeError("Socket is closed", { code: "ERR_SOCKET_CLOSED" }));
        return;
      }
      if (chunk.length === 0) {
        cb();
        return;
      }
      const id = this.#id;
      const length = chunk.length;
      ops.op_nextrs_socket_write(id, chunk).then(
        () => {
          this.#bytesWritten += length;
          this.#refreshTimeout();
          cb();
          this.#notifyWritesDone();
        },
        (error) => {
          if (this.#id !== id || this.destroyed) {
            // Cancelled by destroy(): the bytes were not written.
            cb(nodeError("Cannot call write after a stream was destroyed", { code: "ERR_STREAM_DESTROYED" }));
            return;
          }
          cb(socketError(error, { syscall: "write" }));
        },
      );
    }

    _final(cb) {
      if (this.connecting) {
        // end() before 'connect': the FIN follows the connection, as in Node.
        this.once("connect", () => this._final(cb));
        return;
      }
      if (this.#id === null || this.#handedOver) {
        cb();
        return;
      }
      ops.op_nextrs_socket_shutdown(this.#id).then(
        () => cb(),
        (error) => {
          if (this.destroyed) cb();
          else cb(socketError(error, { syscall: "shutdown" }));
        },
      );
    }

    // --- teardown ---------------------------------------------------------
    _destroy(error, cb) {
      this.#clearTimeout();
      this.connecting = false;
      this.#hadError = !!error;
      if (this.#id !== null && !this.#handedOver) {
        ops.op_nextrs_socket_close(this.#id, !!error);
      }
      this.#id = null;
      const hadError = !!error;
      cb(error);
      // Node's 'close' carries hadError and follows 'error' from a later
      // event-loop phase (the handle's close callback), after the
      // microtasks that 'error' resolved have run.
      setImmediate(() => this.emit("close", hadError));
    }

    destroySoon() {
      if (this.writable) this.end();
      if (this.writableFinished) this.destroy();
      else this.once("finish", this.destroy);
    }

    resetAndDestroy() {
      this.destroy();
      return this;
    }

    // --- options and state ---------------------------------------------------
    setTimeout(msecs, callback) {
      if (typeof msecs !== "number" || Number.isNaN(msecs) || msecs < 0) {
        throw typeError(`The "msecs" argument must be of type number. Received ${describeReceived(msecs)}`, "ERR_INVALID_ARG_TYPE");
      }
      this.#clearTimeout();
      if (msecs === 0) {
        this.timeout = 0;
        if (callback !== undefined) this.removeListener("timeout", callback);
        return this;
      }
      this.timeout = msecs;
      const timer = setTimeout(() => {
        // Only an event: the application decides what to do.
        if (this.#timer === timer) this.emit("timeout");
      }, msecs);
      timer.unref();
      this.#timer = timer;
      if (callback !== undefined) this.once("timeout", callback);
      return this;
    }

    #refreshTimeout() {
      if (this.#timer !== null) this.#timer.refresh();
    }

    #clearTimeout() {
      if (this.#timer !== null) {
        clearTimeout(this.#timer);
        this.#timer = null;
      }
    }

    setNoDelay(noDelay = true) {
      noDelay = !!noDelay;
      if (this.#id === null || this.connecting) {
        this.#pendingNoDelay = noDelay;
        return this;
      }
      try {
        ops.op_nextrs_socket_set_nodelay(this.#id, noDelay);
      } catch (error) {
        // Node ignores setsockopt failures.
        ops.op_nextrs_diagnostic("socket-option", `setNoDelay failed: ${error.message}`);
      }
      return this;
    }

    setKeepAlive(enable = false, initialDelay = 0) {
      if (this.#id === null || this.connecting) {
        this.#pendingKeepAlive = [!!enable, initialDelay | 0];
        return this;
      }
      this.#applyKeepAlive(!!enable, initialDelay | 0);
      return this;
    }

    #applyKeepAlive(enable, delay) {
      try {
        ops.op_nextrs_socket_set_keepalive(this.#id, enable, Math.max(0, delay));
      } catch (error) {
        // Node ignores setsockopt failures.
        ops.op_nextrs_diagnostic("socket-option", `setKeepAlive failed: ${error.message}`);
      }
    }

    // Process lifetime is not driven by the JavaScript event loop in
    // NextRS: accepted for compatibility, no effect.
    ref() {
      return this;
    }

    unref() {
      return this;
    }

    address() {
      if (this.localAddress === undefined) return {};
      return { address: this.localAddress, family: this.localFamily, port: this.localPort };
    }

    get pending() {
      return this.#id === null || this.connecting;
    }

    get readyState() {
      if (this.connecting) return "opening";
      if (this.readable && this.writable) return "open";
      if (this.readable && !this.writable) return "readOnly";
      if (!this.readable && this.writable) return "writeOnly";
      return "closed";
    }

    get bytesWritten() {
      return this.#bytesWritten + this.writableLength;
    }

    get bufferSize() {
      return this.writableLength;
    }

    // --- used by node:tls for STARTTLS upgrades ---------------------------
    // Hands the Rust id to a TLSSocket: this socket stops reading, its idle
    // timer stops (the TLSSocket has its own), and it no longer closes the
    // id itself.
    _nextrsHandOver() {
      const id = this.#id;
      if (id === null || this.connecting) return null;
      this.#handedOver = true;
      this.#clearTimeout();
      return id;
    }

    _nextrsWritesPending() {
      return this._writableState.writing || this.writableLength > 0;
    }

    _nextrsOnceWritesDone(callback) {
      this.#writesDone.push(callback);
    }

    #notifyWritesDone() {
      if (this.#writesDone.length === 0 || this._nextrsWritesPending()) return;
      const waiting = this.#writesDone;
      this.#writesDone = [];
      // After the stream has finished its own bookkeeping for this write.
      process.nextTick(() => {
        for (const callback of waiting) callback();
      });
    }

    get _nextrsHandedOver() {
      return this.#handedOver;
    }

    // Takes over a connected plain socket's id (node:tls, STARTTLS): this
    // socket is connected from now on, without a 'connect' event of its own.
    _nextrsAdopt(id, from) {
      this.#id = id;
      this.connecting = false;
      this.#peerEnded = false;
      this._host = from._host;
      this.remoteAddress = from.remoteAddress;
      this.remotePort = from.remotePort;
      this.remoteFamily = from.remoteFamily;
      this.localAddress = from.localAddress;
      this.localPort = from.localPort;
      this.localFamily = from.localFamily;
    }

    get _nextrsId() {
      return this.#id;
    }
  }

  function connect(...args) {
    const { options, cb } = normalizeArgs(args);
    const socket = new Socket(options);
    return socket.connect(options, cb);
  }

  let defaultAutoSelectFamily = true;
  let defaultAutoSelectFamilyAttemptTimeout = 250;

  const net = {
    Socket,
    Stream: Socket,
    connect,
    createConnection: connect,
    isIP,
    isIPv4,
    isIPv6,
    getDefaultAutoSelectFamily: () => defaultAutoSelectFamily,
    setDefaultAutoSelectFamily(value) {
      if (typeof value !== "boolean") throw typeError(`The "value" argument must be of type boolean. Received ${describeReceived(value)}`, "ERR_INVALID_ARG_TYPE");
      defaultAutoSelectFamily = value;
    },
    getDefaultAutoSelectFamilyAttemptTimeout: () => defaultAutoSelectFamilyAttemptTimeout,
    setDefaultAutoSelectFamilyAttemptTimeout(value) {
      if (typeof value !== "number") throw typeError(`The "value" argument must be of type number. Received ${describeReceived(value)}`, "ERR_INVALID_ARG_TYPE");
      defaultAutoSelectFamilyAttemptTimeout = Math.max(10, value);
    },
  };
  // Server, createServer, BlockList, SocketAddress: Node's shape, throwing
  // NextRSUnsupportedError when used.
  registerBuiltin("net", () => partialModule("net", net));

  internal.net = { Socket, socketError, isIP, validatePort, normalizeArgs, inRootContext };
})(globalThis);
