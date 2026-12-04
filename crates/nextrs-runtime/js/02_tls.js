// NextRS bootstrap, part 5: node:tls, TLS client connections over the
// sockets of 02_net.js (tls.rs drives rustls over the same stream).
//
// Verification is always on. `rejectUnauthorized: false` is refused with
// ERR_NEXTRS_TLS_VERIFY_REQUIRED unless the operator listed the destination
// in --net-tls-insecure; `checkServerIdentity` can only add a rejection;
// NODE_TLS_REJECT_UNAUTHORIZED has no effect. TLS 1.2 and 1.3, no session
// resumption, no renegotiation. `tls.connect({ socket })` upgrades a
// connected plain socket in place (STARTTLS: pg, postgres.js, mysql2).
"use strict";

((globalThis) => {
  // Compiled on first use (02_node.js lazyBuiltin) as a function of the
  // runtime internals, which are no longer reachable from globalThis then.
  const internal = nextrsInternal;
  const { ops, unsupported, registerBuiltin, nodeError, partialModule } = internal;
  const { Socket, socketError, isIP, normalizeArgs, validatePort, inRootContext } = internal.net;
  const { Buffer } = internal;

  const kOptions = Symbol("nextrs.tls.options");
  const kInfo = Symbol("nextrs.tls.info");
  const kSecure = Symbol("nextrs.tls.secure");
  const kPlain = Symbol("nextrs.tls.plain");
  const kPeer = Symbol("nextrs.tls.peer");
  const kReadWanted = Symbol("nextrs.tls.readWanted");

  const ignoredOnce = new Set();
  function ignoredOption(name, detail) {
    if (ignoredOnce.has(name)) return;
    ignoredOnce.add(name);
    ops.op_nextrs_diagnostic("ignored-option", `node:tls option '${name}' is ignored: ${detail}`);
  }

  function typeError(message, code) {
    return nodeError(message, { code, name: "TypeError" });
  }

  // --- PEM material -------------------------------------------------------
  function pemText(value, name) {
    if (typeof value === "string") return value;
    if (Buffer.isBuffer(value) || value instanceof Uint8Array) return Buffer.from(value.buffer, value.byteOffset, value.byteLength).toString("utf8");
    throw typeError(`The "${name}" argument must be of type string or an instance of Buffer. Received ${typeof value}`, "ERR_INVALID_ARG_TYPE");
  }

  function pemList(value, name) {
    if (value === undefined || value === null) return undefined;
    const list = Array.isArray(value) ? value : [value];
    return list.map((item) => pemText(item, name));
  }

  function version(value, name, fallback) {
    if (value === undefined || value === null) return fallback;
    switch (value) {
      case "TLSv1.2":
        return 2;
      case "TLSv1.3":
        return 3;
      case "TLSv1":
      case "TLSv1.1":
        if (name === "minVersion") {
          ignoredOption(name, `${value} is below what NextRS offers; TLS 1.2 is the floor`);
          return 2;
        }
        throw nodeError(`The "${name}" option ${value} cannot be satisfied: NextRS supports TLS 1.2 and 1.3`, { code: "ERR_TLS_INVALID_PROTOCOL_VERSION" });
      default:
        throw typeError(`The "${name}" option must be one of: 'TLSv1.2', 'TLSv1.3'. Received ${String(value)}`, "ERR_TLS_INVALID_PROTOCOL_VERSION");
    }
  }

  function alpnList(value) {
    if (value === undefined || value === null) return [];
    if (Array.isArray(value)) return value.map((p) => (Buffer.isBuffer(p) ? p.toString() : String(p)));
    if (typeof value === "string") return [value];
    if (Buffer.isBuffer(value) || value instanceof Uint8Array) {
      // Node's wire format: length-prefixed names.
      const out = [];
      for (let i = 0; i < value.length; ) {
        const len = value[i];
        out.push(Buffer.from(value.buffer, value.byteOffset + i + 1, len).toString());
        i += 1 + len;
      }
      return out;
    }
    throw typeError('The "ALPNProtocols" option must be a string, an array or a Buffer', "ERR_INVALID_ARG_TYPE");
  }

  function keyEntry(entry) {
    if (entry !== null && typeof entry === "object" && !Buffer.isBuffer(entry) && !(entry instanceof Uint8Array) && "pem" in entry) {
      if (entry.passphrase !== undefined) unsupported("node:tls", "createSecureContext", "encrypted private keys (passphrase)");
      return entry.pem;
    }
    return entry;
  }

  // The options tls.connect adds to a secure context: ALPN and versions
  // (material comes from the context).
  function connectionOptions(options) {
    return {
      alpn: alpnList(options.ALPNProtocols),
      minVersion: version(options.minVersion, "minVersion", 2),
      maxVersion: version(options.maxVersion, "maxVersion", 3),
    };
  }

  // The context options tls.rs understands, from Node's option names.
  function contextOptions(options) {
    if (options.pfx !== undefined) unsupported("node:tls", "createSecureContext", "pfx bundles; give cert and key as PEM");
    for (const name of ["ciphers", "ecdhCurve", "crl", "secureProtocol", "sigalgs", "honorCipherOrder", "dhparam", "sessionIdContext", "ticketKeys", "privateKeyEngine", "privateKeyIdentifier", "clientCertEngine", "secureOptions"]) {
      if (options[name] !== undefined) ignoredOption(name, "rustls fixes the cipher suites, curves and TLS options");
    }
    if (options.passphrase !== undefined) unsupported("node:tls", "createSecureContext", "encrypted private keys (passphrase)");
    return {
      ca: pemList(options.ca, "ca"),
      cert: options.cert === undefined ? undefined : pemList(options.cert, "cert").join("\n"),
      key: options.key === undefined ? undefined : pemList(Array.isArray(options.key) ? options.key.map((k) => keyEntry(k)) : options.key, "key").join("\n"),
      alpn: alpnList(options.ALPNProtocols),
      minVersion: version(options.minVersion, "minVersion", 2),
      maxVersion: version(options.maxVersion, "maxVersion", 3),
    };
  }

  function contextError(error) {
    const text = String(error?.message ?? error);
    const message = text.replace(/^ERR_[A-Z_]+: /, "");
    const code = /ca:|cert:|key:/.test(message) ? "ERR_OSSL_PEM_NO_START_LINE" : "ERR_TLS_INVALID_CONTEXT";
    return nodeError(message, { code });
  }

  // --- SecureContext ------------------------------------------------------
  const contexts = new FinalizationRegistry((handle) => ops.op_nextrs_tls_context_release(handle));

  class SecureContext {
    constructor(handle, options) {
      // Node exposes the native handle as `context`.
      this.context = handle;
      this[kOptions] = options;
    }
  }

  function createSecureContext(options = {}) {
    const opts = contextOptions(options);
    let handle;
    try {
      handle = ops.op_nextrs_tls_context(opts);
    } catch (error) {
      throw contextError(error);
    }
    const context = new SecureContext(handle, opts);
    contexts.register(context, handle);
    return context;
  }

  // --- certificates -------------------------------------------------------
  function certificateObject(der, chain, index) {
    const raw = Buffer.from(der.buffer, der.byteOffset, der.byteLength);
    let parsed;
    try {
      parsed = ops.op_nextrs_x509_parse(der);
    } catch (error) {
      // A certificate the field parser does not understand: the bytes are
      // still available (verification happened in rustls, not here).
      ops.op_nextrs_diagnostic("tls-certificate", `peer certificate fields not parsed: ${error.message}`);
      return { raw, subject: {}, issuer: {} };
    }
    const cert = {
      subject: parsed.subject,
      issuer: parsed.issuer,
      subjectaltname: parsed.subjectaltname ?? undefined,
      valid_from: parsed.validFrom,
      valid_to: parsed.validTo,
      serialNumber: parsed.serialNumber,
      fingerprint: parsed.fingerprint,
      fingerprint256: parsed.fingerprint256,
      fingerprint512: parsed.fingerprint512,
      ca: parsed.isCa,
      raw,
    };
    if (chain) {
      const next = chain[index + 1];
      // Node links issuerCertificate up the chain, ending at the trust
      // store's root, which links to itself. NextRS has the chain the peer
      // sent: the last certificate links to itself only when self-signed;
      // an intermediate whose root was not sent has no link.
      if (next) cert.issuerCertificate = certificateObject(next, chain, index + 1);
      else if (JSON.stringify(cert.subject) === JSON.stringify(cert.issuer)) cert.issuerCertificate = cert;
    }
    return cert;
  }

  function checkServerIdentity(hostname, cert) {
    if (typeof hostname !== "string") throw typeError(`The "hostname" argument must be of type string. Received ${typeof hostname}`, "ERR_INVALID_ARG_TYPE");
    let reason;
    if (cert?.raw) {
      reason = ops.op_nextrs_tls_check_identity(hostname, cert.raw) ?? undefined;
    } else {
      // Without the DER (an object the application built): Node's rules on
      // the subjectaltname text, with the CN as a fallback when there are
      // no DNS names.
      const names = String(cert?.subjectaltname ?? "")
        .split(",")
        .map((n) => n.trim())
        .filter(Boolean)
        .map((entry) => {
          const at = entry.indexOf(":");
          return at === -1 ? ["", entry] : [entry.slice(0, at), entry.slice(at + 1)];
        });
      const ip = isIP(hostname);
      const host = hostname.toLowerCase().replace(/\.$/, "");
      const dnsMatch = (pattern) => {
        pattern = pattern.toLowerCase().replace(/\.$/, "");
        if (pattern.startsWith("*.")) {
          const suffix = pattern.slice(2);
          // Node: a wildcard needs at least two labels after it.
          if (suffix.split(".").length < 2) return false;
          const head = host.slice(0, -(suffix.length + 1));
          return host.endsWith(`.${suffix}`) && head.length > 0 && !head.includes(".");
        }
        return pattern === host;
      };
      let matches;
      if (ip) {
        matches = names.some(([kind, value]) => kind === "IP Address" && value.toLowerCase() === hostname.toLowerCase());
      } else {
        const dnsNames = names.filter(([kind]) => kind === "DNS").map(([, value]) => value);
        matches = dnsNames.length ? dnsNames.some(dnsMatch) : typeof cert?.subject?.CN === "string" && dnsMatch(cert.subject.CN);
      }
      if (!matches) reason = names.length ? `Host: ${hostname}. is not in the cert's altnames: ${names.map(([k, v]) => (k ? `${k}:${v}` : v)).join(", ")}` : `Cert does not contain a DNS name`;
    }
    if (reason === undefined) return undefined;
    const error = nodeError(`Hostname/IP does not match certificate's altnames: ${reason}`, { code: "ERR_TLS_CERT_ALTNAME_INVALID" });
    error.reason = reason;
    error.host = hostname;
    error.cert = cert;
    return error;
  }

  // --- TLSSocket ----------------------------------------------------------
  class TLSSocket extends Socket {
    encrypted = true;
    authorized = false;
    authorizationError = undefined;
    alpnProtocol = false;
    servername = undefined;

    constructor(socket, options = {}) {
      if (socket !== undefined && socket !== null && !(socket instanceof Socket)) {
        unsupported("node:tls", "TLSSocket", "wrapping a stream that is not a net.Socket");
      }
      if (options.isServer) unsupported("node:tls", "TLSSocket", "server-side TLS");
      super(options);
      this[kOptions] = options;
      this[kInfo] = null;
      this[kSecure] = false;
      this[kPlain] = socket ?? null;
      this[kPeer] = null;
      // The handshake starts once the TCP connection exists: at once for a
      // connected socket handed in, else after our own 'connect'.
      if (socket) {
        this.once("close", () => socket.destroy());
        socket.once("close", () => {
          if (!this.destroyed) this.destroy();
        });
        if (socket.connecting || socket.pending) {
          socket.once("connect", () => this.#adopt(socket));
        } else {
          this.#adopt(socket);
        }
      } else {
        this.once("connect", () => this.#start());
      }
    }

    #adopt(socket) {
      if (this.destroyed) return;
      // A write still in flight on the plain socket (the STARTTLS request
      // itself) completes first.
      if (socket._nextrsWritesPending()) {
        socket._nextrsOnceWritesDone(() => this.#adopt(socket));
        return;
      }
      const id = socket._nextrsHandOver();
      if (id === null) {
        this.destroy(nodeError("The wrapped socket is not connected", { code: "ERR_SOCKET_CLOSED" }));
        return;
      }
      this._nextrsAdopt(id, socket);
      if (this[kOptions].timeout) this.setTimeout(this[kOptions].timeout);
      this.#start();
    }

    // No plain reads before the handshake: the stream's request is
    // remembered and served once secure (readable-stream waits for a push
    // after asking).
    _read() {
      if (!this[kSecure]) {
        this[kReadWanted] = true;
        return;
      }
      super._read();
    }

    // Writes before the handshake wait for it, as Node's TLSSocket buffers
    // them; a close before that fails them.
    _write(chunk, encoding, cb) {
      if (this[kSecure]) {
        super._write(chunk, encoding, cb);
        return;
      }
      this.#afterSecure(() => super._write(chunk, encoding, cb), cb);
    }

    _writev(chunks, cb) {
      if (this[kSecure]) {
        super._writev(chunks, cb);
        return;
      }
      this.#afterSecure(() => super._writev(chunks, cb), cb);
    }

    _final(cb) {
      if (this[kSecure] || this.destroyed) {
        super._final(cb);
        return;
      }
      this.#afterSecure(() => super._final(cb), cb);
    }

    #afterSecure(run, cb) {
      const onClose = () => {
        this.off("secureConnect", onSecure);
        cb(nodeError("Socket closed before the TLS handshake completed", { code: "ERR_SOCKET_CLOSED_BEFORE_CONNECTION" }));
      };
      const onSecure = () => {
        this.off("close", onClose);
        run();
      };
      this.once("secureConnect", onSecure);
      this.once("close", onClose);
    }

    #start() {
      if (this.destroyed || this[kSecure]) return;
      const options = this[kOptions];
      const plain = this[kPlain];
      const host = options.host ?? plain?._host ?? this._host ?? "localhost";
      const serverName = options.servername ?? host;
      if (typeof serverName !== "string" || serverName.length === 0) {
        this.destroy(typeError('The "servername" option must be a non-empty string', "ERR_INVALID_ARG_TYPE"));
        return;
      }
      this.servername = serverName;
      const insecure = options.rejectUnauthorized === false;
      let context = null;
      let contextOpts = {};
      try {
        if (options.secureContext) {
          if (!(options.secureContext instanceof SecureContext)) {
            throw typeError('The "secureContext" option must be a tls.SecureContext', "ERR_INVALID_ARG_TYPE");
          }
          context = options.secureContext.context;
          // The connection adds ALPN and versions on top of the context.
          contextOpts = connectionOptions(options);
        } else {
          contextOpts = contextOptions(options);
        }
      } catch (error) {
        this.destroy(error);
        return;
      }
      for (const name of ["session", "requestOCSP", "pskCallback", "enableTrace", "allowPartialTrustChain"]) {
        if (options[name] !== undefined) ignoredOption(name, "session resumption, OCSP, PSK and tracing are not available");
      }
      const id = this._nextrsId;
      // The destination the opt-in is judged against is the one the policy
      // checked at connect; JavaScript does not name it here.
      const promise = ops.op_nextrs_socket_upgrade_tls(id, { serverName, context, options: contextOpts, insecure });
      inRootContext(() => {
        promise.then(
          (info) => this.#secure(info, options),
          (error) => {
            if (this.destroyed || this._nextrsId !== id) return;
            this.destroy(tlsError(error));
          },
        );
      });
    }

    #secure(info, options) {
      if (this.destroyed) return;
      this[kInfo] = info;
      this.alpnProtocol = info.alpnProtocol ?? false;
      this.authorized = info.authorized;
      if (!info.authorized) {
        const match = /^([A-Z][A-Z0-9_]+): /.exec(info.authorizationError ?? "");
        this.authorizationError = match ? match[1] : "UNABLE_TO_VERIFY_LEAF_SIGNATURE";
      } else {
        this.authorizationError = null;
      }
      if (typeof options.checkServerIdentity === "function") {
        // Runs after the built-in check, so it can only add a rejection.
        let verdict;
        try {
          verdict = options.checkServerIdentity(this.servername, this.getPeerCertificate());
        } catch (error) {
          verdict = error;
        }
        if (verdict) {
          this.authorized = false;
          this.authorizationError = verdict.code ?? "ERR_TLS_CERT_ALTNAME_INVALID";
          this.destroy(verdict);
          return;
        }
      }
      this[kSecure] = true;
      this.emit("secure");
      this.emit("secureConnect");
      if (this[kReadWanted]) {
        // The stream asked while the handshake was pending: serve it now.
        this[kReadWanted] = false;
        super._read();
      } else {
        this.read(0);
      }
    }

    getPeerCertificate(detailed = false) {
      const info = this[kInfo];
      if (!info || info.peerCertificates.length === 0) return {};
      if (!detailed) {
        this[kPeer] ??= certificateObject(info.peerCertificates[0], null, 0);
        return this[kPeer];
      }
      return certificateObject(info.peerCertificates[0], info.peerCertificates, 0);
    }

    getPeerX509Certificate() {
      return unsupported("node:tls", "TLSSocket.getPeerX509Certificate", "X509Certificate objects");
    }

    getCertificate() {
      return {};
    }

    getX509Certificate() {
      return unsupported("node:tls", "TLSSocket.getX509Certificate", "X509Certificate objects");
    }

    getProtocol() {
      return this[kInfo]?.protocol ?? null;
    }

    getCipher() {
      return this[kInfo]?.cipher ?? {};
    }

    getEphemeralKeyInfo() {
      return this[kInfo] ? {} : null;
    }

    getSession() {
      return undefined;
    }

    getTLSTicket() {
      return undefined;
    }

    isSessionReused() {
      return false;
    }

    setMaxSendFragment() {
      return true;
    }

    disableRenegotiation() {}

    renegotiate(options, callback) {
      if (typeof callback === "function") process.nextTick(callback, nodeError("Renegotiation is not supported", { code: "ERR_TLS_RENEGOTIATION_DISABLED" }));
      return false;
    }

    getFinished() {
      return undefined;
    }

    getPeerFinished() {
      return undefined;
    }

    getSharedSigalgs() {
      return [];
    }

    exportKeyingMaterial() {
      return unsupported("node:tls", "TLSSocket.exportKeyingMaterial");
    }

    enableTrace() {}
  }

  // Op errors: "CODE: message" with Node's verification codes (CERT_HAS_EXPIRED,
  // DEPTH_ZERO_SELF_SIGNED_CERT, UNABLE_TO_GET_ISSUER_CERT_LOCALLY,
  // ERR_TLS_CERT_ALTNAME_INVALID, ERR_SSL_*), or socket errors.
  function tlsError(raw) {
    const error = socketError(raw);
    if (error.code === "ERR_NEXTRS_TLS_VERIFY_REQUIRED") ops.op_nextrs_diagnostic("tls-verify-required", error.message);
    return error;
  }

  // tls.connect(options[, cb]) | (port[, host][, options][, cb])
  function normalizeTlsArgs(args) {
    if (args.length > 0 && typeof args[0] !== "object") {
      const options = { port: args[0] };
      let i = 1;
      if (typeof args[i] === "string") options.host = args[i++];
      if (args[i] !== null && typeof args[i] === "object") Object.assign(options, args[i++]);
      const cb = typeof args[i] === "function" ? args[i] : null;
      return { options, cb };
    }
    return normalizeArgs(args);
  }

  function connect(...args) {
    const { options, cb } = normalizeTlsArgs(args);
    if (options.path !== undefined) unsupported("node:tls", "connect", "IPC sockets (path)");
    const tlssock = new TLSSocket(options.socket, options);
    if (cb) tlssock.once("secureConnect", cb);
    if (!options.socket) {
      const host = options.host ?? "localhost";
      const port = validatePort(options.port);
      // Fast refusal before anything is contacted; Rust decides again at the
      // upgrade against the destination it checked.
      if (options.rejectUnauthorized === false && !ops.op_nextrs_tls_insecure_allowed(host, port)) {
        // Refused before anything is contacted.
        const error = nodeError(
          `certificate verification cannot be disabled by the application (rejectUnauthorized: false for tcp://${host}:${options.port}); trust the server's CA with --net-ca-file or the ca option, or have the operator list the destination in --net-tls-insecure`,
          { code: "ERR_NEXTRS_TLS_VERIFY_REQUIRED" },
        );
        ops.op_nextrs_diagnostic("tls-verify-required", error.message);
        process.nextTick(() => tlssock.destroy(error));
        return tlssock;
      }
      tlssock.connect(options);
    }
    return tlssock;
  }

  let rootCertificates;
  const tls = {
    connect,
    TLSSocket,
    SecureContext,
    createSecureContext,
    checkServerIdentity,
    get rootCertificates() {
      rootCertificates ??= Object.freeze(ops.op_nextrs_tls_root_certificates());
      return rootCertificates;
    },
    getCiphers: () => ["tls_aes_256_gcm_sha384", "tls_aes_128_gcm_sha256", "tls_chacha20_poly1305_sha256", "ecdhe-ecdsa-aes256-gcm-sha384", "ecdhe-ecdsa-aes128-gcm-sha256", "ecdhe-ecdsa-chacha20-poly1305", "ecdhe-rsa-aes256-gcm-sha384", "ecdhe-rsa-aes128-gcm-sha256", "ecdhe-rsa-chacha20-poly1305"],
    DEFAULT_MIN_VERSION: "TLSv1.2",
    DEFAULT_MAX_VERSION: "TLSv1.3",
    DEFAULT_ECDH_CURVE: "auto",
    DEFAULT_CIPHERS: "TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256:TLS_AES_128_GCM_SHA256:ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-CHACHA20-POLY1305:ECDHE-ECDSA-CHACHA20-POLY1305",
    CLIENT_RENEG_LIMIT: 3,
    CLIENT_RENEG_WINDOW: 600,
  };
  // Server, createServer, createServerSecurePair and the rest keep Node's
  // shape and throw NextRSUnsupportedError.
  registerBuiltin("tls", () => partialModule("tls", tls));

  internal.tls = { TLSSocket, checkServerIdentity };
})(globalThis);
