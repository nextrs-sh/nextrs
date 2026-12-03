// node:tls scenarios for tests/tls.rs. ?case=<name>; the test's servers and
// PEM material arrive as headers: x-tls (TLS echo, certificate for
// localhost and 127.0.0.1), x-tls-alpn (offers ALPN "postgresql"),
// x-tls-mtls (requires a client certificate), x-tls-expired, x-tls-wrongname
// (certificate for other.example), x-tls-selfsigned, x-tls-noclose (closes
// without close_notify), x-starttls (plaintext "READY", "STARTTLS" ->
// "OK", then TLS), x-starttls-inject (plaintext after "OK"), x-plain (plain
// echo), x-silent (accepts, never answers), x-denied (no rule allows it);
// x-ca, x-other-ca, x-client-cert, x-client-key (base64 PEM). Answers JSON.
const net = require("node:net");
const tls = require("node:tls");
const { createHash } = require("node:crypto");

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const pem = (h, name) => Buffer.from(h[name], "base64").toString();
const target = (h, name) => {
  const [host, port] = h[name].split(":");
  return { host, port: Number(port) };
};

function describe(error) {
  if (!error) return null;
  return { name: error.name, message: String(error.message), code: error.code ?? null, syscall: error.syscall ?? null, reason: error.reason ?? null, host: error.host ?? null };
}

function watch(socket, events) {
  for (const name of ["connect", "ready", "secure", "secureConnect", "end", "finish", "timeout", "session"]) {
    socket.on(name, () => events.push(name));
  }
  socket.on("data", (chunk) => events.push(`data:${chunk.length}`));
  socket.on("close", (hadError) => events.push(`close:${hadError}`));
  socket.on("error", (error) => events.push(`error:${error.code}`));
}

const closed = (socket) => new Promise((resolve) => socket.once("close", resolve));
const once = (socket, name) => new Promise((resolve) => socket.once(name, resolve));
const failure = (socket) => new Promise((resolve) => socket.once("error", resolve));

async function echoOver(socket, text) {
  let received = "";
  const done = new Promise((resolve) => {
    socket.on("data", (chunk) => {
      received += chunk.toString();
      if (received.length >= text.length) resolve();
    });
  });
  socket.write(text);
  await done;
  return received;
}

function summary(socket) {
  const cert = socket.getPeerCertificate();
  return {
    encrypted: socket.encrypted,
    authorized: socket.authorized,
    authorizationError: socket.authorizationError,
    protocol: socket.getProtocol(),
    cipher: socket.getCipher(),
    alpnProtocol: socket.alpnProtocol,
    servername: socket.servername,
    sessionReused: socket.isSessionReused(),
    subject: cert.subject,
    issuer: cert.issuer,
    subjectaltname: cert.subjectaltname,
    validFrom: cert.valid_from,
    validTo: cert.valid_to,
    fingerprint256: cert.fingerprint256,
    rawLength: cert.raw?.length ?? 0,
    serial: cert.serialNumber,
  };
}

const cases = {
  // Direct TLS to an IP address: verified against the IP SAN; the
  // connection's own ca replaces the roots.
  async direct(h) {
    const events = [];
    const socket = tls.connect({ ...target(h, "x-tls"), ca: pem(h, "x-ca") });
    watch(socket, events);
    await once(socket, "secureConnect");
    const info = summary(socket);
    const detailed = socket.getPeerCertificate(true);
    info.issuerIsCa = detailed.issuerCertificate?.ca ?? null;
    info.issuerSubject = detailed.issuerCertificate?.subject ?? null;
    info.chainEndsAtRoot = detailed.issuerCertificate?.issuerCertificate === detailed.issuerCertificate;
    const received = await echoOver(socket, "ping over tls");
    socket.end();
    await closed(socket);
    return { events, info, received, readyState: socket.readyState };
  },

  // By name, with the server's CA trusted through --net-ca-file.
  async configuredCa(h) {
    const events = [];
    const socket = tls.connect({ ...target(h, "x-tls"), servername: "localhost" });
    watch(socket, events);
    await once(socket, "secureConnect");
    const received = await echoOver(socket, "configured");
    socket.end();
    await closed(socket);
    return { events, authorized: socket.authorized, servername: socket.servername, received };
  },

  async untrusted(h) {
    const events = [];
    const socket = tls.connect({ ...target(h, "x-tls") });
    watch(socket, events);
    const error = await failure(socket);
    await closed(socket);
    return { events, error: describe(error), authorized: socket.authorized };
  },

  async selfSigned(h) {
    const socket = tls.connect({ ...target(h, "x-tls-selfsigned") });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error) };
  },

  async wrongName(h) {
    const socket = tls.connect({ ...target(h, "x-tls-wrongname"), ca: pem(h, "x-ca"), servername: "localhost" });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    // The certificate itself is fine for its own name.
    const ok = tls.connect({ ...target(h, "x-tls-wrongname"), ca: pem(h, "x-ca"), servername: "other.example" });
    ok.on("error", () => {});
    await once(ok, "secureConnect");
    const authorized = ok.authorized;
    ok.destroy();
    await closed(ok);
    return { error: describe(error), otherNameAuthorized: authorized };
  },

  async expired(h) {
    const socket = tls.connect({ ...target(h, "x-tls-expired"), ca: pem(h, "x-ca") });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error) };
  },

  async caAsLeaf(h) {
    const socket = tls.connect({ ...target(h, "x-tls-ca-as-leaf"), ca: pem(h, "x-ca"), servername: "localhost" });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error) };
  },

  async otherCa(h) {
    const socket = tls.connect({ ...target(h, "x-tls"), ca: pem(h, "x-other-ca") });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error) };
  },

  // rejectUnauthorized: false without the operator's opt-in: refused
  // before anything is contacted.
  async insecureRefused(h) {
    const events = [];
    const socket = tls.connect({ ...target(h, "x-tls"), rejectUnauthorized: false });
    watch(socket, events);
    const error = await failure(socket);
    await closed(socket);
    return { events, error: describe(error) };
  },

  // With the opt-in: connected, unauthorized, the verifier's verdict kept.
  async insecureAllowed(h) {
    const events = [];
    const socket = tls.connect({ ...target(h, "x-tls"), rejectUnauthorized: false });
    watch(socket, events);
    await once(socket, "secureConnect");
    const info = summary(socket);
    const received = await echoOver(socket, "insecure");
    socket.end();
    await closed(socket);
    return { events, info, received };
  },

  // STARTTLS: plaintext preamble on a net.Socket, then tls.connect({ socket }).
  async starttls(h) {
    const plainEvents = [];
    const events = [];
    const { host, port } = target(h, "x-starttls");
    const plain = net.connect({ host, port });
    watch(plain, plainEvents);
    const greeting = await once(plain, "data");
    plain.write("STARTTLS\n");
    const reply = await once(plain, "data");
    const socket = tls.connect({ socket: plain, ca: pem(h, "x-ca"), servername: "localhost" });
    watch(socket, events);
    await once(socket, "secureConnect");
    const info = summary(socket);
    const received = await echoOver(socket, "secret over starttls");
    socket.end();
    await closed(socket);
    await sleep(20);
    return { greeting: greeting.toString(), reply: reply.toString(), events, plainEvents, info, received, plainDestroyed: plain.destroyed };
  },

  // Plaintext injected after the "OK" reply is parsed as TLS and fails.
  async starttlsInjection(h) {
    const { host, port } = target(h, "x-starttls-inject");
    const plain = net.connect({ host, port });
    plain.on("error", () => {});
    await once(plain, "data");
    plain.write("STARTTLS\n");
    await once(plain, "data");
    const socket = tls.connect({ socket: plain, ca: pem(h, "x-ca"), servername: "localhost" });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error), plainDestroyed: plain.destroyed };
  },

  // A server that does not speak TLS.
  async plaintextServer(h) {
    const socket = tls.connect({ ...target(h, "x-plain"), ca: pem(h, "x-ca") });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error) };
  },

  async cancelHandshake(h) {
    const events = [];
    const socket = tls.connect({ ...target(h, "x-silent"), ca: pem(h, "x-ca") });
    watch(socket, events);
    await once(socket, "connect");
    await sleep(50);
    const state = { secure: events.includes("secureConnect"), readyState: socket.readyState };
    socket.destroy();
    await closed(socket);
    return { events, state };
  },

  async alpn(h) {
    const socket = tls.connect({ ...target(h, "x-tls-alpn"), ca: pem(h, "x-ca"), ALPNProtocols: ["postgresql", "h2"] });
    socket.on("error", () => {});
    await once(socket, "secureConnect");
    const alpn = socket.alpnProtocol;
    const received = await echoOver(socket, "alpn");
    socket.end();
    await closed(socket);
    // Without offering ALPN: none negotiated.
    const none = tls.connect({ ...target(h, "x-tls-alpn"), ca: pem(h, "x-ca") });
    none.on("error", () => {});
    await once(none, "secureConnect");
    const noneAlpn = none.alpnProtocol;
    none.destroy();
    await closed(none);
    return { alpn, received, noneAlpn };
  },

  async mtls(h) {
    const ca = pem(h, "x-ca");
    const withCert = tls.connect({ ...target(h, "x-tls-mtls"), ca, cert: pem(h, "x-client-cert"), key: pem(h, "x-client-key") });
    withCert.on("error", () => {});
    await once(withCert, "secureConnect");
    const received = await echoOver(withCert, "client cert");
    withCert.end();
    await closed(withCert);
    const without = tls.connect({ ...target(h, "x-tls-mtls"), ca });
    without.on("error", () => {});
    const error = await failure(without);
    await closed(without);
    return { received, withoutCert: describe(error) };
  },

  async secureContext(h) {
    const context = tls.createSecureContext({ ca: pem(h, "x-ca") });
    const results = [];
    for (let i = 0; i < 2; i += 1) {
      const socket = tls.connect({ ...target(h, "x-tls"), secureContext: context });
      socket.on("error", () => {});
      await once(socket, "secureConnect");
      results.push(socket.authorized);
      socket.destroy();
      await closed(socket);
    }
    const code = (fn) => {
      try {
        fn();
        return "no error";
      } catch (error) {
        return `${error.name}:${error.code}`;
      }
    };
    return {
      results,
      hasContext: typeof context.context === "number",
      badCa: code(() => tls.createSecureContext({ ca: "not a certificate" })),
      badKey: code(() => tls.createSecureContext({ cert: pem(h, "x-client-cert"), key: "garbage" })),
      certWithoutKey: code(() => tls.createSecureContext({ cert: pem(h, "x-client-cert") })),
      oldMin: code(() => tls.createSecureContext({ minVersion: "TLSv1" })),
      oldMax: code(() => tls.createSecureContext({ maxVersion: "TLSv1.1" })),
      pfx: code(() => tls.createSecureContext({ pfx: Buffer.alloc(1) })),
    };
  },

  async checkServerIdentity(h) {
    const ca = pem(h, "x-ca");
    const calls = [];
    const ok = tls.connect({
      ...target(h, "x-tls"),
      ca,
      servername: "localhost",
      checkServerIdentity(host, cert) {
        calls.push([host, typeof cert.subjectaltname]);
        return undefined;
      },
    });
    ok.on("error", () => {});
    await once(ok, "secureConnect");
    const cert = ok.getPeerCertificate();
    const authorized = ok.authorized;
    ok.destroy();
    await closed(ok);
    const rejecting = tls.connect({
      ...target(h, "x-tls"),
      ca,
      checkServerIdentity() {
        const error = new Error("pinned certificate mismatch");
        error.code = "ERR_TLS_CERT_ALTNAME_INVALID";
        return error;
      },
    });
    rejecting.on("error", () => {});
    const error = await failure(rejecting);
    await closed(rejecting);
    const direct = tls.checkServerIdentity("localhost", cert);
    const directIp = tls.checkServerIdentity("127.0.0.1", cert);
    const mismatch = tls.checkServerIdentity("other.example", cert);
    return { calls, authorized, rejected: describe(error), direct: direct ?? null, directIp: directIp ?? null, mismatch: describe(mismatch), mismatchHost: mismatch?.host ?? null };
  },

  // The peer closes the TCP connection without close_notify: Node treats it
  // as the end of the stream.
  async peerCloseWithoutNotify(h) {
    const events = [];
    const socket = tls.connect({ ...target(h, "x-tls-noclose"), ca: pem(h, "x-ca") });
    watch(socket, events);
    await once(socket, "secureConnect");
    let received = "";
    socket.on("data", (chunk) => {
      received += chunk.toString();
    });
    socket.write("bye");
    await closed(socket);
    return { events, received };
  },

  async denied(h) {
    const socket = tls.connect({ ...target(h, "x-denied"), ca: pem(h, "x-ca") });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error) };
  },

  async limit(h) {
    const sockets = [];
    const outcomes = [];
    for (let i = 0; i < 6; i += 1) {
      const socket = tls.connect({ ...target(h, "x-tls"), ca: pem(h, "x-ca") });
      sockets.push(socket);
      outcomes.push(
        new Promise((resolve) => {
          socket.once("secureConnect", () => resolve("secure"));
          socket.once("error", (error) => resolve(error.code));
        }),
      );
    }
    const results = await Promise.all(outcomes);
    for (const socket of sockets) socket.destroy();
    await Promise.all(sockets.map((socket) => (socket.closed ? null : closed(socket))));
    return { secure: results.filter((r) => r === "secure").length, limited: results.filter((r) => r === "ERR_NEXTRS_NET_LIMIT").length, other: results.filter((r) => r !== "secure" && r !== "ERR_NEXTRS_NET_LIMIT") };
  },

  // Handshakes left pending (the peer never answers): the test replaces
  // the isolate and checks that they are gone.
  async leakHandshakes(h) {
    for (let i = 0; i < 3; i += 1) {
      const socket = tls.connect({ ...target(h, "x-silent"), ca: pem(h, "x-ca") });
      socket.on("error", () => {});
      await once(socket, "connect");
      globalThis.__leaked = (globalThis.__leaked ?? []).concat(socket);
    }
    return { pending: globalThis.__leaked.length };
  },

  // 1 MiB each way over TLS: many records per read and write.
  async large(h) {
    const socket = tls.connect({ ...target(h, "x-tls"), ca: pem(h, "x-ca") });
    socket.on("error", () => {});
    await once(socket, "secureConnect");
    const size = 1024 * 1024;
    const payload = Buffer.alloc(size);
    for (let i = 0; i < size; i += 1) payload[i] = (i * 13) & 0xff;
    const hash = createHash("sha256");
    let received = 0;
    const done = new Promise((resolve) => {
      socket.on("data", (chunk) => {
        hash.update(chunk);
        received += chunk.length;
        if (received >= size) resolve();
      });
    });
    // One large write (exercises the record-size loop) and chunked writes.
    socket.write(payload.subarray(0, size / 2));
    for (let offset = size / 2; offset < size; offset += 64 * 1024) socket.write(payload.subarray(offset, offset + 64 * 1024));
    await done;
    socket.end();
    await closed(socket);
    return { received, match: hash.digest("hex") === createHash("sha256").update(payload).digest("hex"), bytesWritten: socket.bytesWritten, bytesRead: socket.bytesRead };
  },

  // STARTTLS with rejectUnauthorized: false while naming an opted-in
  // destination that is not the socket's: judged against the real one.
  async starttlsSpoof(h) {
    const { host, port } = target(h, "x-starttls");
    const listed = target(h, "x-tls");
    const plain = net.connect({ host, port });
    plain.on("error", () => {});
    await once(plain, "data");
    plain.write("STARTTLS\n");
    await once(plain, "data");
    const socket = tls.connect({ socket: plain, host: listed.host, port: listed.port, servername: "localhost", rejectUnauthorized: false });
    socket.on("error", () => {});
    const error = await failure(socket);
    await closed(socket);
    return { error: describe(error), plainDestroyed: plain.destroyed };
  },

  async contextAlpn(h) {
    const context = tls.createSecureContext({ ca: pem(h, "x-ca") });
    const socket = tls.connect({ ...target(h, "x-tls-alpn"), secureContext: context, ALPNProtocols: ["postgresql"] });
    socket.on("error", () => {});
    await once(socket, "secureConnect");
    const alpn = socket.alpnProtocol;
    socket.destroy();
    await closed(socket);
    // A string port, as environment variables give it.
    const { host, port } = target(h, "x-tls");
    const str = tls.connect({ host, port: String(port), ca: pem(h, "x-ca") });
    str.on("error", () => {});
    await once(str, "secureConnect");
    const stringPort = str.authorized;
    str.destroy();
    await closed(str);
    return { alpn, stringPort };
  },

  async module() {
    return {
      rootCertificates: Array.isArray(tls.rootCertificates) ? tls.rootCertificates.length : null,
      defaults: [tls.DEFAULT_MIN_VERSION, tls.DEFAULT_MAX_VERSION],
      ciphers: tls.getCiphers().length > 0,
      exports: ["connect", "TLSSocket", "createSecureContext", "checkServerIdentity", "createServer", "Server"].map((k) => typeof tls[k]),
      serverUnsupported: (() => {
        try {
          tls.createServer();
          return "no error";
        } catch (error) {
          return error.code;
        }
      })(),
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
    result = { error: describe(error) ?? { message: String(error) } };
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(result));
};
