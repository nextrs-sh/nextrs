// node:net scenarios for tests/sockets.rs. ?case=<name>; the test's servers
// arrive as headers: x-echo (echoes, half-closes after the client does),
// x-flood (writes without end), x-silent (accepts, never writes), x-greet
// (writes "hello" then closes), x-closed (nothing listens), x-denied (a
// listening port no rule allows). Answers JSON; failures as { error }
// with status 200 so the test sees them. The same file runs under Node
// (../node-sockets.mjs) to compare the results.
const net = require("node:net");
const { AsyncLocalStorage } = require("node:async_hooks");
const { createHash } = require("node:crypto");

const als = new AsyncLocalStorage();
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function describe(error) {
  if (!error) return null;
  return {
    name: error.name,
    message: String(error.message),
    code: error.code ?? null,
    errno: error.errno ?? null,
    syscall: error.syscall ?? null,
    address: error.address ?? null,
    port: error.port ?? null,
  };
}

// Records the Node events a database client observes, in order.
function watch(socket, events) {
  for (const name of ["connect", "ready", "end", "finish", "drain", "timeout", "lookup"]) {
    socket.on(name, () => events.push(name));
  }
  socket.on("data", (chunk) => events.push(`data:${chunk.length}`));
  socket.on("close", (hadError) => events.push(`close:${hadError}`));
  socket.on("error", (error) => events.push(`error:${error.code}`));
}

const closed = (socket) => new Promise((resolve) => socket.once("close", resolve));
const once = (socket, name) => new Promise((resolve) => socket.once(name, resolve));

function connectTo(target, options = {}) {
  const [host, port] = target.split(":");
  return net.connect({ host, port: Number(port), ...options });
}

const cases = {
  // Request/response, client ends: connect, ready, data, finish, end, close.
  async echo(h) {
    const events = [];
    const socket = connectTo(h["x-echo"]);
    watch(socket, events);
    const states = { afterConnectCall: socket.readyState, pending: socket.pending, connecting: socket.connecting };
    await once(socket, "connect");
    states.connected = socket.readyState;
    states.connectingAfter = socket.connecting;
    states.remoteFamily = socket.remoteFamily;
    states.remotePort = socket.remotePort;
    states.localAddressIsRemote = socket.localAddress === socket.remoteAddress;
    states.address = Object.keys(socket.address()).sort();
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    const wrote = socket.write("ping");
    await new Promise((resolve) => {
      const check = () => (received.length >= 4 ? resolve() : socket.once("data", check));
      check();
    });
    states.afterData = socket.readyState;
    socket.end();
    await closed(socket);
    states.closed = socket.readyState;
    return { events, received, wrote, bytesRead: socket.bytesRead, bytesWritten: socket.bytesWritten, destroyed: socket.destroyed, states };
  },

  // Writes before 'connect' are queued and sent once connected.
  async writeBeforeConnect(h) {
    const events = [];
    const socket = connectTo(h["x-echo"]);
    watch(socket, events);
    const wrote = [socket.write("a"), socket.write("bc")];
    const pendingBefore = socket.pending;
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    await new Promise((resolve) => {
      const check = () => (received.length >= 3 ? resolve() : socket.once("data", check));
      check();
    });
    socket.end();
    await closed(socket);
    return { events, received, wrote, pendingBefore };
  },

  // The peer closes first: data, end, (auto end) finish, close(false).
  async greet(h) {
    const events = [];
    const socket = connectTo(h["x-greet"]);
    watch(socket, events);
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    await closed(socket);
    return { events, received, allowHalfOpen: socket.allowHalfOpen, readyState: socket.readyState };
  },

  // allowHalfOpen: the socket stays writable after the peer's FIN.
  async halfOpen(h) {
    const events = [];
    const socket = connectTo(h["x-greet"], { allowHalfOpen: true });
    watch(socket, events);
    socket.resume();
    await once(socket, "end");
    const state = { readyState: socket.readyState, writable: socket.writable, readable: socket.readable };
    await sleep(50);
    const stillOpen = !socket.destroyed;
    socket.end();
    await closed(socket);
    return { events, state, stillOpen };
  },

  async refused(h) {
    const events = [];
    const socket = connectTo(h["x-closed"]);
    watch(socket, events);
    const error = await once(socket, "error");
    await closed(socket);
    return { events, error: describe(error), connecting: socket.connecting, destroyed: socket.destroyed };
  },

  // A destination no rule allows: refused before anything is sent.
  async denied(h) {
    const events = [];
    const socket = connectTo(h["x-denied"]);
    watch(socket, events);
    const error = await once(socket, "error");
    await closed(socket);
    return { events, error: describe(error) };
  },

  // A refused connect (nothing listening) and a denied one (no rule),
  // created as ioredis creates its socket: inside a process.nextTick
  // callback that resolves a promise with it; the socket is inspected and
  // its 'error' listener added when that promise settles. Under Node the
  // socket is still connecting then, and the listener sees the error.
  async connectStateAfterCreation(h) {
    const out = {};
    for (const [name, target] of [["refused", h["x-closed"]], ["denied", h["x-denied"]]]) {
      const socket = await new Promise((resolve) => process.nextTick(() => resolve(connectTo(target))));
      const state = { connecting: socket.connecting, destroyed: socket.destroyed };
      const error = await once(socket, "error");
      await closed(socket);
      out[name] = { ...state, error: error.code };
    }
    return out;
  },

  // Spellings of an unlisted port's address, and other hosts on a listed
  // port: refused before contact. (Numeric spellings of a listed address
  // are that address, and allowed: see allowedLiteral.)
  async deniedLiteral(h) {
    const [, deniedPort] = h["x-denied"].split(":");
    const [, echoPort] = h["x-echo"].split(":");
    const results = {};
    const attempts = [
      ["2130706433", deniedPort],
      ["0x7f.0.0.1", deniedPort],
      ["0177.0.0.1", deniedPort],
      ["[::ffff:127.0.0.1]", echoPort],
      ["::1", echoPort],
      ["169.254.169.254", echoPort],
      ["10.0.0.1", echoPort],
      ["localhost", echoPort],
    ];
    for (const [host, port] of attempts) {
      const socket = net.connect({ host, port: Number(port) });
      const error = await once(socket, "error");
      await closed(socket);
      results[`${host}:${port === deniedPort ? "denied" : "echo"}`] = error.code;
    }
    return results;
  },

  // A listed address in another numeric spelling is the same address.
  async allowedLiteral(h) {
    const [, port] = h["x-echo"].split(":");
    const results = {};
    for (const host of ["2130706433", "0x7f.0.0.1", "127.1"]) {
      const socket = net.connect({ host, port: Number(port) });
      await once(socket, "connect");
      results[host] = socket.remoteAddress;
      socket.destroy();
      await closed(socket);
    }
    return results;
  },

  async deniedHttpRule(h) {
    const socket = connectTo(h["x-http-only"]);
    const error = await once(socket, "error");
    await closed(socket);
    return { error: describe(error) };
  },

  // More sockets than the isolate's cap: the extra ones fail at once.
  async limit(h) {
    const sockets = [];
    const outcomes = [];
    const closes = [];
    for (let i = 0; i < 12; i += 1) {
      const socket = connectTo(h["x-silent"]);
      sockets.push(socket);
      closes.push(closed(socket));
      outcomes.push(
        new Promise((resolve) => {
          socket.once("connect", () => resolve("connected"));
          socket.once("error", (error) => resolve(error.code));
        }),
      );
    }
    const results = await Promise.all(outcomes);
    for (const socket of sockets) socket.destroy();
    await Promise.all(closes);
    // After closing, the cap is free again.
    const again = connectTo(h["x-silent"]);
    const afterClose = await new Promise((resolve) => {
      again.once("connect", () => resolve("connected"));
      again.once("error", (error) => resolve(error.code));
    });
    again.destroy();
    await closed(again);
    return { connected: results.filter((r) => r === "connected").length, limited: results.filter((r) => r === "ERR_NEXTRS_NET_LIMIT").length, other: results.filter((r) => r !== "connected" && r !== "ERR_NEXTRS_NET_LIMIT"), afterClose };
  },

  // setTimeout emits 'timeout' only; the socket stays open until destroyed.
  async timeout(h) {
    const events = [];
    const socket = connectTo(h["x-silent"], { timeout: 150 });
    watch(socket, events);
    const started = Date.now();
    await once(socket, "timeout");
    const elapsed = Date.now() - started;
    const open = !socket.destroyed && socket.readyState === "open";
    // Activity refreshes the idle timer: with a 600 ms timer, a write at
    // 300 ms moves the deadline to ~900 ms.
    socket.setTimeout(600);
    const refreshed = Date.now();
    socket.write("x");
    await sleep(300);
    socket.write("y");
    await once(socket, "timeout");
    const second = Date.now() - refreshed;
    socket.setTimeout(0);
    socket.destroy();
    await closed(socket);
    return { events, elapsed, open, second, timeoutValue: socket.timeout };
  },

  // A paused socket pulls nothing: bytesRead stops growing; resume continues.
  async pauseResume(h) {
    const socket = connectTo(h["x-flood"]);
    await once(socket, "connect");
    await once(socket, "data");
    socket.pause();
    await sleep(100);
    const paused = socket.bytesRead;
    await sleep(300);
    const stillPaused = socket.bytesRead;
    const highWaterMark = socket.readableHighWaterMark;
    const buffered = socket.readableLength;
    socket.resume();
    await sleep(200);
    const resumed = socket.bytesRead;
    socket.destroy();
    await closed(socket);
    return { grewWhilePaused: stillPaused - paused, resumedGrowth: resumed - stillPaused > 0, bufferedAtMostOneChunk: buffered <= Math.max(highWaterMark, 65536) * 2, destroyed: socket.destroyed };
  },

  // cork/uncork and writev: everything arrives, in order.
  async cork(h) {
    const socket = connectTo(h["x-echo"]);
    await once(socket, "connect");
    socket.cork();
    for (let i = 0; i < 5; i += 1) socket.write(`part${i}|`);
    const beforeUncork = socket.bytesWritten;
    process.nextTick(() => socket.uncork());
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    await new Promise((resolve) => {
      const check = () => (received.length >= 30 ? resolve() : socket.once("data", check));
      check();
    });
    socket.end();
    await closed(socket);
    return { received, beforeUncork };
  },

  // 1 MiB through the echo server, verified by hash; write() reports
  // backpressure and 'drain' follows.
  async large(h) {
    const socket = connectTo(h["x-echo"]);
    await once(socket, "connect");
    const size = 1024 * 1024;
    const payload = Buffer.alloc(size);
    for (let i = 0; i < size; i += 1) payload[i] = (i * 7) & 0xff;
    const hash = createHash("sha256");
    let received = 0;
    const done = new Promise((resolve) => {
      socket.on("data", (chunk) => {
        hash.update(chunk);
        received += chunk.length;
        if (received >= size) resolve();
      });
    });
    const writeResults = [];
    let drains = 0;
    socket.on("drain", () => {
      drains += 1;
    });
    for (let offset = 0; offset < size; offset += 64 * 1024) {
      writeResults.push(socket.write(payload.subarray(offset, offset + 64 * 1024)));
    }
    await done;
    socket.end();
    await closed(socket);
    const expected = createHash("sha256").update(payload).digest("hex");
    return { received, match: hash.digest("hex") === expected, sawBackpressure: writeResults.includes(false), drains: drains > 0, bytesWritten: socket.bytesWritten, bytesRead: socket.bytesRead };
  },

  // Destroying while connecting: no 'connect', close(false).
  async destroyWhileConnecting(h) {
    const events = [];
    const socket = connectTo(h["x-echo"]);
    watch(socket, events);
    const state = socket.readyState;
    socket.destroy();
    await closed(socket);
    return { events, state, destroyed: socket.destroyed, connecting: socket.connecting };
  },

  // A destroyed socket may connect again (Node allows it).
  async reconnect(h) {
    const events = [];
    const socket = connectTo(h["x-echo"]);
    watch(socket, events);
    await once(socket, "connect");
    socket.destroy();
    await closed(socket);
    events.push("--");
    socket.connect(Number(h["x-echo"].split(":")[1]), "127.0.0.1");
    await once(socket, "connect");
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    socket.write("again");
    await once(socket, "data");
    socket.end();
    await closed(socket);
    return { events, received };
  },

  // A failed connect, then connect() again from the 'close' handler (a
  // driver's reconnect; Node, like NextRS, cannot finish a stream that
  // reconnects from inside 'error', before its own close bookkeeping).
  async reconnectAfterFailure(h) {
    const events = [];
    const socket = connectTo(h["x-closed"]);
    watch(socket, events);
    const [echoHost, echoPort] = h["x-echo"].split(":");
    await new Promise((resolve) => {
      socket.once("close", () => {
        events.push("--reconnect");
        socket.connect(Number(echoPort), echoHost);
        socket.once("connect", resolve);
      });
    });
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    socket.write("after failure");
    await once(socket, "data");
    socket.end();
    await closed(socket);
    // Destroy while connecting, then connect again once closed: the first
    // attempt's cancelled connect never touches the second.
    const quick = connectTo(h["x-echo"]);
    const quickEvents = [];
    watch(quick, quickEvents);
    quick.destroy();
    await closed(quick);
    quick.connect(Number(echoPort), echoHost);
    await once(quick, "connect");
    await sleep(50);
    const stillOpen = !quick.destroyed && quick.readyState === "open";
    quick.end();
    await closed(quick);
    return { events, received, quickEvents, stillOpen };
  },

  // end() before 'connect': finish after the connection, FIN sent (the echo
  // server half-closes in turn), close without error.
  async endBeforeConnect(h) {
    const events = [];
    const socket = connectTo(h["x-echo"]);
    watch(socket, events);
    socket.write("early");
    socket.end();
    const finishedBeforeConnect = socket.writableFinished;
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    await closed(socket);
    return { events, received, finishedBeforeConnect };
  },

  // A name that does not resolve: Node's getaddrinfo error shape.
  async dnsError(h) {
    const [, port] = h["x-echo"].split(":");
    const socket = net.connect({ host: "nowhere.invalid", port: Number(port) });
    const error = await once(socket, "error");
    await closed(socket);
    return { error: describe(error), hostname: error.hostname ?? null };
  },

  // setKeepAlive/setNoDelay before and after connect, ref/unref chaining.
  async options(h) {
    const socket = new net.Socket();
    const chain = [socket.setKeepAlive(true, 1000) === socket, socket.setNoDelay(true) === socket, socket.ref() === socket, socket.unref() === socket, socket.setTimeout(0) === socket];
    const [host, port] = h["x-echo"].split(":");
    socket.connect(Number(port), host);
    await once(socket, "connect");
    const after = [socket.setKeepAlive(false) === socket, socket.setNoDelay(false) === socket, socket.setNoDelay() === socket];
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    socket.write("opts");
    await once(socket, "data");
    socket.end();
    await closed(socket);
    return { chain, after, received };
  },

  // Argument validation, as Node throws synchronously.
  async badArgs() {
    const code = (fn) => {
      try {
        fn();
        return "no error";
      } catch (error) {
        return `${error.name}:${error.code}`;
      }
    };
    return {
      badPort: code(() => net.connect({ host: "127.0.0.1", port: 70000 })),
      negativePort: code(() => net.connect(-1, "127.0.0.1")),
      noPort: code(() => net.connect({ host: "127.0.0.1" })),
      // Node 22 defers the family check to the lookup; NextRS validates it
      // synchronously.
      badFamily: code(() => net.connect({ host: "127.0.0.1", port: 1, family: 5 }).on("error", () => {})),
      // Node connects to the IPC path (and fails asynchronously); NextRS
      // refuses IPC synchronously.
      path: code(() => net.connect({ path: "/tmp/x.sock" }).on("error", () => {})),
      localAddress: code(() => net.connect({ host: "127.0.0.1", port: 1, localAddress: "127.0.0.1" }).on("error", () => {})),
      localPort: code(() => net.connect({ host: "127.0.0.1", port: 1, localPort: 4000 }).on("error", () => {})),
      // Empty values bind nothing, as in Node (undici passes these).
      localUnset: code(() => net.connect({ host: "127.0.0.1", port: 1, localAddress: null, localPort: 0 }).on("error", () => {}).destroy()),
      fd: code(() => new net.Socket({ fd: 3 })),
      server: code(() => net.createServer()),
      isIP: ["127.0.0.1", "::1", "fe80::1%eth0", "::ffff:127.0.0.1", "1.2.3", "256.0.0.1", "example.com", "", "2001:db8::1::2", "::", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7:8:9", "[::1]"].map((v) => net.isIP(v)),
      isIPv4: [net.isIPv4("10.0.0.1"), net.isIPv4("10.0.0"), net.isIPv4(1)],
      isIPv6: [net.isIPv6("::1"), net.isIPv6("::g"), net.isIPv6("1::2::3")],
      exports: ["Socket", "Stream", "connect", "createConnection", "createServer", "Server", "isIP", "isIPv4", "isIPv6", "BlockList", "SocketAddress"].map((k) => typeof net[k]),
    };
  },

  // Async context: code awaiting the socket keeps its store; the socket's
  // own event callbacks run outside any request store (NextRS; Node keeps
  // the creation context, which is a documented difference).
  async context(h) {
    return als.run({ request: "r1" }, async () => {
      const socket = connectTo(h["x-echo"]);
      const seen = {};
      socket.on("connect", () => {
        seen.inConnect = als.getStore()?.request ?? null;
      });
      socket.on("data", () => {
        seen.inData = als.getStore()?.request ?? null;
      });
      await once(socket, "connect");
      seen.afterAwaitConnect = als.getStore()?.request ?? null;
      socket.write("ctx");
      await once(socket, "data");
      seen.afterAwaitData = als.getStore()?.request ?? null;
      socket.end();
      await closed(socket);
      return seen;
    });
  },

  // Opens sockets and leaves them open: the test then replaces the isolate
  // and checks that they are gone.
  async leak(h) {
    const sockets = [];
    for (let i = 0; i < 4; i += 1) {
      const socket = connectTo(h["x-silent"]);
      sockets.push(once(socket, "connect"));
      socket.on("error", () => {});
      globalThis.__leaked = (globalThis.__leaked ?? []).concat(socket);
    }
    await Promise.all(sockets);
    return { open: globalThis.__leaked.length };
  },

  // An error while reading: the peer resets after the client wrote.
  async reset(h) {
    const events = [];
    const socket = connectTo(h["x-reset"]);
    watch(socket, events);
    await once(socket, "connect");
    socket.write("trigger");
    const error = await once(socket, "error");
    await closed(socket);
    return { events, error: describe(error) };
  },

  // Connecting with a signal that aborts.
  async abort(h) {
    const events = [];
    const controller = new AbortController();
    const socket = connectTo(h["x-silent"], { signal: controller.signal });
    watch(socket, events);
    await once(socket, "connect");
    controller.abort();
    const error = await once(socket, "error");
    await closed(socket);
    return { events, errorName: error.name };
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
    result = { error: describe(error) ?? { message: String(error) } };
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(result));
};
