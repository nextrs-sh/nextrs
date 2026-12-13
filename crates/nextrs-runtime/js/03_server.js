// NextRS bootstrap, part 4: Node's IncomingMessage/ServerResponse built from
// Rust-side request data (no sockets exist in JavaScript), and the request
// loop that calls each compiled route's `handler(req, res, ctx)`, the way
// Next's own server does.
"use strict";

((globalThis) => {
  const internal = globalThis.__nextrsInternal;
  const { core, ops, boot, Module, Buffer, stream, path, requestScope } = internal;
  const { Readable, Writable } = stream;

  // op_nextrs_response_write results (response.rs WriteStatus).
  const WRITE_ACCEPTED = 0;
  const WRITE_FULL = 1;
  const WRITE_BUSY = 2;
  // op_nextrs_count kinds (metrics.rs).
  const COUNT_REQUEST_TIMEOUT = 1;
  const COUNT_WAIT_UNTIL_TIMEOUT = 2;
  const COUNT_HANDLER_ERROR = 3;

  // Request body failures from op_nextrs_request_read, as Node reports
  // them: an aborted upload is ECONNRESET "aborted".
  function bodyError(error) {
    const message = String(error?.message ?? error);
    if (message.startsWith("ECONNRESET")) {
      const aborted = new Error("aborted");
      aborted.code = "ECONNRESET";
      return aborted;
    }
    const tooLarge = message.startsWith("ERR_NEXTRS_BODY_TOO_LARGE");
    const failure = new Error(message.replace(/^[A-Z_]+: /, ""));
    failure.code = tooLarge ? "ERR_NEXTRS_BODY_TOO_LARGE" : "ERR_NEXTRS_BODY";
    if (tooLarge) failure.status = failure.statusCode = 413;
    return failure;
  }

  // Node's rules for combining repeated request headers
  // (IncomingMessage#_addHeaderLine).
  const DROP_DUPLICATES = new Set([
    "age", "authorization", "content-length", "content-type", "etag", "expires", "from", "host",
    "if-modified-since", "if-unmodified-since", "last-modified", "location", "max-forwards",
    "proxy-authorization", "referer", "retry-after", "server", "user-agent",
  ]);

  // Ordinary objects, as in Node (getHeaders() is the null-prototype one).
  // Header names are client input: only own properties count, so a
  // `constructor` or `hasOwnProperty` header becomes an ordinary value and
  // a `__proto__` header is dropped, as Node 24 does.
  function headersObject(pairs) {
    const headers = {};
    for (const [rawName, value] of pairs) {
      const name = rawName.toLowerCase();
      if (name === "__proto__") continue;
      if (!Object.hasOwn(headers, name)) {
        headers[name] = name === "set-cookie" ? [value] : value;
      } else if (name === "set-cookie") {
        headers[name].push(value);
      } else if (!DROP_DUPLICATES.has(name)) {
        headers[name] += (name === "cookie" ? "; " : ", ") + value;
      }
    }
    return headers;
  }

  class IncomingMessage extends Readable {
    #id;
    #body;
    #streamed;
    #reading = false;

    constructor(request) {
      super();
      this.method = request.method;
      this.url = request.url;
      this.httpVersion = "1.1";
      this.httpVersionMajor = 1;
      this.httpVersionMinor = 1;
      this.rawHeaders = request.headers.flat();
      this.headers = headersObject(request.headers);
      // Null prototype, as Node's: every header name is an own key.
      this.headersDistinct = { __proto__: null };
      for (const [name, value] of request.headers) (this.headersDistinct[name.toLowerCase()] ??= []).push(value);
      this.trailers = {};
      this.rawTrailers = [];
      this.complete = false;
      this.aborted = false;
      // A description of the connection, not a net.Socket: there is none.
      this.socket = this.connection = Object.freeze({
        encrypted: false,
        remoteAddress: request.remoteAddress ?? undefined,
        remoteFamily: request.remoteAddress?.includes(":") ? "IPv6" : "IPv4",
      });
      this.#id = request.id;
      this.#body = request.body ? Buffer.from(request.body) : null;
      this.#streamed = request.bodyStream;
    }

    _read() {
      if (this.#streamed) {
        this.#pull();
        return;
      }
      if (this.#body) {
        const body = this.#body;
        this.#body = null;
        this.push(body);
      }
      this.complete = true;
      this.push(null);
    }

    // One host read per _read(): the connection is only read as fast as
    // the handler consumes, so an unread body costs no memory here.
    #pull() {
      if (this.#reading) return;
      this.#reading = true;
      ops.op_nextrs_request_read(this.#id).then(
        (chunk) => {
          this.#reading = false;
          if (chunk === null) {
            this.complete = true;
            this.push(null);
          } else {
            this.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength));
          }
        },
        (error) => {
          this.#reading = false;
          const failure = bodyError(error);
          if (failure.code === "ECONNRESET") {
            this.aborted = true;
            this.emit("aborted");
          }
          this.destroy(failure);
        },
      );
    }

    setTimeout(_ms, callback) {
      if (callback) this.once("timeout", callback);
      return this;
    }
  }

  const kHeaders = Symbol("headers");
  const kId = Symbol("request id");

  // The largest piece of a response chunk handed to the host at once.
  const MAX_NATIVE_CHUNK = 1024 * 1024;

  class ServerResponse extends Writable {
    constructor(req, id) {
      super({ decodeStrings: true });
      this.req = req;
      this[kId] = id;
      this[kHeaders] = new Map();
      this.statusCode = 200;
      this.statusMessage = undefined;
      this.headersSent = false;
      this.sendDate = true;
      this.chunkedEncoding = false;
      this.useChunkedEncodingByDefault = true;
      this.strictContentLength = false;
      this.socket = this.connection = req.socket;
      this.on("finish", () => {
        this.finished = true;
      });
      this.finished = false;
    }

    setHeader(name, value) {
      if (this.headersSent) {
        const error = new Error("Cannot set headers after they are sent to the client");
        error.code = "ERR_HTTP_HEADERS_SENT";
        throw error;
      }
      this[kHeaders].set(String(name).toLowerCase(), { name: String(name), value });
      return this;
    }

    appendHeader(name, value) {
      const existing = this.getHeader(name);
      if (existing === undefined) return this.setHeader(name, value);
      const values = [existing, value].flat();
      return this.setHeader(name, values);
    }

    getHeader(name) {
      return this[kHeaders].get(String(name).toLowerCase())?.value;
    }

    getHeaders() {
      const out = Object.create(null);
      for (const [key, { value }] of this[kHeaders]) out[key] = value;
      return out;
    }

    getHeaderNames() {
      return [...this[kHeaders].keys()];
    }

    getRawHeaderNames() {
      return [...this[kHeaders].values()].map(({ name }) => name);
    }

    hasHeader(name) {
      return this[kHeaders].has(String(name).toLowerCase());
    }

    removeHeader(name) {
      if (this.headersSent) {
        const error = new Error("Cannot remove headers after they are sent to the client");
        error.code = "ERR_HTTP_HEADERS_SENT";
        throw error;
      }
      this[kHeaders].delete(String(name).toLowerCase());
    }

    writeHead(statusCode, reason, headers) {
      if (typeof reason !== "string") {
        headers = reason;
        reason = undefined;
      }
      this.statusCode = statusCode;
      if (reason !== undefined) this.statusMessage = reason;
      if (Array.isArray(headers)) {
        for (let i = 0; i < headers.length; i += 2) this.appendHeader(headers[i], headers[i + 1]);
      } else if (headers) {
        for (const [name, value] of Object.entries(headers)) this.setHeader(name, value);
      }
      this.#sendHead();
      return this;
    }

    flushHeaders() {
      this.#sendHead();
    }

    #sendHead() {
      if (this.headersSent) return;
      this.headersSent = true;
      const pairs = [];
      for (const { name, value } of this[kHeaders].values()) {
        for (const item of Array.isArray(value) ? value : [value]) pairs.push([name, String(item)]);
      }
      if (!ops.op_nextrs_response_head(this[kId], this.statusCode, pairs)) this.#clientGone();
    }

    // Flow control: the write callback is held while the host's buffer
    // for this response is full, so writableLength grows, write() returns
    // false and 'drain' waits for the client, as with a slow socket in
    // Node. A write after the client left is dropped; destroy() emits
    // 'close', which aborts the render.
    _write(chunk, _encoding, callback) {
      this.#sendHead();
      if (chunk.length === 0) {
        callback();
        return;
      }
      this.#offer(chunk, callback);
    }

    #offer(chunk, callback) {
      // A chunk above MAX_NATIVE_CHUNK is offered in pieces (views, no
      // copy): the host copies what it accepts, so one res.end(hugeBody)
      // would otherwise hold a second, native copy of the whole body until
      // a slow client had read it (RES-02).
      if (chunk.length > MAX_NATIVE_CHUNK) {
        const rest = chunk.subarray(MAX_NATIVE_CHUNK);
        this.#offer(chunk.subarray(0, MAX_NATIVE_CHUNK), (error) => {
          if (error || this.destroyed) callback(error);
          else this.#offer(rest, callback);
        });
        return;
      }
      switch (ops.op_nextrs_response_write(this[kId], chunk)) {
        case WRITE_ACCEPTED:
          callback();
          return;
        case WRITE_FULL:
          this.#afterDrain(null, callback);
          return;
        case WRITE_BUSY:
          this.#afterDrain(chunk, callback);
          return;
        default:
          this.#clientGone();
          callback();
      }
    }

    #afterDrain(retry, callback) {
      ops.op_nextrs_response_drain(this[kId]).then((open) => {
        if (!open) {
          this.#clientGone();
          callback();
        } else if (retry) {
          this.#offer(retry, callback);
        } else {
          callback();
        }
      });
    }

    _final(callback) {
      this.#sendHead();
      ops.op_nextrs_response_end(this[kId]);
      callback();
    }

    #clientGone() {
      if (!this.destroyed) this.destroy();
    }

    // Node's ServerResponse never errors on a destroyed connection; it
    // just stops writing. 'close' tells Next.js to abort rendering.
    _destroy(error, callback) {
      if (!this.writableFinished) ops.op_nextrs_response_error(this[kId], String(error?.message ?? "response destroyed"));
      callback(null);
    }

    setTimeout(_ms, callback) {
      if (callback) this.once("timeout", callback);
      return this;
    }

    // Body-less informational responses are not supported.
    writeContinue() {
      internal.unsupported("http.ServerResponse", "writeContinue");
    }

    writeEarlyHints() {
      internal.unsupported("http.ServerResponse", "writeEarlyHints");
    }
  }

  // ---------------------------------------------------------------------
  // Request loop
  // ---------------------------------------------------------------------
  const distDir = boot.distDir;
  const entries = new Map();
  const rootRequire = Module.createRequire(path.join(boot.projectDir, "nextrs-host.js"));

  // Next's NoFallbackError (next/dist/shared/lib/no-fallback-error.external),
  // thrown by a page handler for params it has no prerender or fallback for.
  const isNoFallbackError = (error) =>
    error instanceof Error && error.constructor?.name === "NoFallbackError" && error.message === "Internal: NoFallbackError";

  function loadEntry(file) {
    if (!entries.has(file)) entries.set(file, rootRequire(file));
    return entries.get(file);
  }

  function errorText(error) {
    return String(error?.stack ?? error);
  }

  // Paths only: query strings can carry tokens.
  function describe(request) {
    return `${request.method} ${request.url.split("?")[0]}`;
  }

  const encoder = new TextEncoder();

  // The request deadline passed. A response that has not started becomes
  // a 504 (sent directly, so the handler's own later writes hit a
  // destroyed stream and are dropped); a started one is aborted. 'close'
  // then tells Next.js to stop rendering.
  function expire(request, req, res) {
    const id = request.id;
    ops.op_nextrs_count(COUNT_REQUEST_TIMEOUT);
    ops.op_nextrs_diagnostic("request-timeout", `${describe(request)} exceeded ${request.timeoutMs} ms`);
    if (!res.headersSent) {
      res.headersSent = true;
      ops.op_nextrs_response_head(id, 504, [
        ["content-type", "text/plain; charset=utf-8"],
        ["cache-control", "no-store"],
        ["x-nextrs-error", "request-timeout"],
      ]);
      ops.op_nextrs_response_write(id, encoder.encode("NextRS: the request exceeded its deadline\n"));
      ops.op_nextrs_response_end(id);
    } else {
      ops.op_nextrs_response_error(id, "request deadline exceeded");
    }
    req.aborted = true;
    req.destroy();
    res.destroy();
  }

  // How long a fetch may outlive its request when the request had no
  // deadline.
  const DETACHED_FETCH_GRACE_MS = 30_000;

  // How long a cancelled request's still-running JavaScript counts against
  // its isolate when the request had no deadline (with one: the deadline
  // again). Past it, it is counted as expired and no longer held (RES-03).
  const ABANDONED_GRACE_MS = 60_000;
  const EXPIRED = Symbol("expired");

  async function serve(request, scope) {
    const id = request.id;
    let timer;
    // Set when the request was cancelled: its handler may still be running
    // (it is no longer awaited), so its fetches are detached.
    let cancelledBy = null;
    // The handler's (or proxy's) promise and the waitUntil work: what a
    // cancelled request may still be running. `open` counts those not yet
    // settled (waitUntil work added later included); `onIdle` is called
    // when it reaches 0.
    const pending = [];
    let open = 0;
    let onIdle = null;
    const settledOne = () => {
      if (--open === 0 && onIdle !== null) onIdle();
    };
    const track = (promise) => {
      open++;
      Promise.resolve(promise).then(settledOne, settledOne);
      return promise;
    };
    // Every waitUntil promise (handler, proxy, Pages error page) is tracked
    // as it is added, whenever that is.
    Object.defineProperty(pending, "push", {
      value: (...promises) => Array.prototype.push.apply(pending, promises.map(track)),
    });
    try {
      const req = new IncomingMessage(request);
      const res = new ServerResponse(req, id);
      for (const [name, value] of request.initialHeaders) res.appendHeader(name, value);
      if (request.initialStatus != null) res.statusCode = request.initialStatus;

      // Settles when the request stops mattering before it finished: the
      // client left, the request was cancelled, or its deadline passed.
      // Neither the handler nor waitUntil work is awaited past that, so a
      // promise that never settles cannot hold the request's slot.
      let cancel;
      const cancelled = new Promise((resolve) => {
        cancel = (reason) => {
          cancelledBy ??= reason;
          resolve(reason);
        };
      });
      ops.op_nextrs_response_closed(id).then((complete) => {
        // complete: the client received every byte the response declared
        // (Content-Length), and HTTP stopped reading before end() was
        // processed. That is a delivered response, not a disconnect.
        if (res.writableFinished || complete) return;
        if (!res.destroyed) {
          req.aborted = true;
          req.destroy();
          res.destroy();
        }
        cancel("closed");
      });
      if (request.timeoutMs != null) {
        timer = setTimeout(() => {
          if (res.writableFinished) {
            ops.op_nextrs_count(COUNT_WAIT_UNTIL_TIMEOUT);
            ops.op_nextrs_diagnostic("wait-until-timeout", `${describe(request)}: waitUntil work abandoned at the deadline`);
          } else {
            expire(request, req, res);
          }
          cancel("timeout");
        }, request.timeoutMs);
      }

      const invocation = request.invocation ?? { kind: "handler" };
      let mod = null;
      let requestMeta = null;
      try {
        if (invocation.kind === "proxy") {
          const work = track(runProxy(request, invocation, req, res, pending));
          await Promise.race([work, cancelled]);
        } else {
          mod = loadEntry(request.entry);
          if (typeof mod.handler !== "function") {
            throw new TypeError(`${request.entry} does not export a handler(req, res, ctx) function`);
          }
          requestMeta = { relativeProjectDir: ".", distDir };
          // next-server's attachRequestMeta: Next builds a route handler's
          // NextRequest URL (host and port) from initURL.
          if (request.initUrl) {
            requestMeta.initURL = request.initUrl;
            requestMeta.initProtocol = request.initUrl.startsWith("https:") ? "https" : "http";
          }
          if (invocation.kind === "routed") Object.assign(requestMeta, routedMeta(invocation));
          // What next start's router server gives every route module
          // (getRouterServerContext merges these request meta values).
          requestMeta.render404 = render404;
          requestMeta.revalidate = revalidateRequest;
          const work = track(
            mod.handler(req, res, {
              waitUntil: (promise) => pending.push(promise),
              requestMeta,
            }),
          );
          await Promise.race([work, cancelled]);
        }
      } catch (error) {
        if (isNoFallbackError(error) && invocation.kind !== "proxy" && !res.headersSent) {
          // The page has no entry for these params (dynamicParams = false,
          // or a fallback-less route): router-server routes the request on
          // without this output, which Rust does when it sees the marker.
          res.statusCode = 404;
          res.setHeader("x-nextrs-error", "no-fallback");
          res.end();
        } else {
          ops.op_nextrs_count(COUNT_HANDLER_ERROR);
          ops.op_nextrs_diagnostic("handler-error", `${describe(request)}: ${errorText(error)}`);
          if (!res.headersSent && requestMeta && isPagesPage(mod) && (await renderPagesError(req, res, error, requestMeta, pending))) {
            // The Pages Router's error page answered (or marked the
            // response for Rust's 500 page).
          } else if (!res.headersSent) {
            // next start answers an exception that escapes the handler
            // (an MPA Server Action error, a CSRF rejection) this way; a
            // proxy exception too (Rust turns the marker into next start's
            // response and never continues to the route).
            res.statusCode = 500;
            res.setHeader("content-type", "text/plain");
            res.setHeader("x-nextrs-error", invocation.kind === "proxy" ? "proxy-exception" : "handler-exception");
            res.end("Internal Server Error");
          } else if (!res.writableEnded) {
            // The response already started: abort it, as Node drops the socket.
            ops.op_nextrs_response_error(id, String(error?.message ?? error));
            res.destroy();
          }
        }
      }
      // Next's pipeToNodeResponse resolves once it has called res.end(),
      // while chunks may still wait for the response's buffer budget (they
      // reach Rust, and then End, only as the consumer drains them: _final
      // runs after the last write). Node keeps the connection past the
      // handler; here the request ends with op_nextrs_request_done, which
      // would drop what is still queued. Wait for the response to finish,
      // or for the request to stop mattering.
      if (res.writableEnded && !res.writableFinished && !res.destroyed) {
        const done = new Promise((resolve) => {
          res.once("finish", resolve);
          res.once("close", resolve);
        });
        await Promise.race([done, cancelled]);
      }
      if (pending.length > 0) {
        const settled = await Promise.race([Promise.allSettled(pending), cancelled]);
        if (Array.isArray(settled)) {
          for (const result of settled) {
            if (result.status === "rejected") ops.op_nextrs_diagnostic("wait-until-error", errorText(result.reason));
          }
        }
      }
    } finally {
      clearTimeout(timer);
      releaseAllLeases(scope);
      // Outbound fetches still open (see 01_fetch.js): after a handler that
      // finished, unread response bodies are released now; everything else
      // (and everything of a cancelled request, whose handler may still be
      // about to read) is detached and ends on its own, or after a grace as
      // long as the request's deadline.
      if (scope.fetches?.size) {
        const open = [...scope.fetches];
        scope.fetches = null;
        const ended = (message) => new DOMException(message, "AbortError");
        const detached = [];
        for (const entry of open) {
          if (cancelledBy === null && entry.unread()) entry.abort(ended("The request that fetched this response ended without reading its body"));
          else detached.push(entry);
        }
        if (detached.length) {
          setTimeout(() => {
            for (const entry of detached) entry.abort(ended("The request that started this fetch ended too long ago"));
          }, request.timeoutMs ?? DETACHED_FETCH_GRACE_MS);
        }
      }
      // Cancelled with work unsettled: the slot is given back now (the
      // response is over), but the work keeps counting against the
      // isolate until it settles or its grace passes (RES-03).
      const unsettled = cancelledBy !== null && open > 0;
      ops.op_nextrs_request_done(id, unsettled);
      if (unsettled) {
        const graceMs = request.timeoutMs ?? ABANDONED_GRACE_MS;
        // Fetches this work starts from now on end with the grace, as its
        // earlier ones do (01_fetch.js).
        scope.detachUntil = Date.now() + Math.min(graceMs, request.timeoutMs ?? DETACHED_FETCH_GRACE_MS);
        let graceTimer;
        const grace = new Promise((resolve) => {
          graceTimer = setTimeout(resolve, graceMs, EXPIRED);
        });
        const idle = new Promise((resolve) => {
          onIdle = resolve;
        });
        Promise.race([idle, grace]).then((outcome) => {
          clearTimeout(graceTimer);
          scope.detachUntil = null;
          if (outcome === EXPIRED) {
            ops.op_nextrs_diagnostic("abandoned-expired", `${describe(request)}: still running ${graceMs} ms after it was cancelled`);
          }
          ops.op_nextrs_request_settled(id, outcome === EXPIRED);
        });
      }
    }
  }

  async function loop() {
    for (;;) {
      const request = await ops.op_nextrs_next_request();
      if (request === null) return;
      // Concurrent: each request runs in its own async context.
      // selfOrigin: the origin of the request's initURL, which Next fetches
      // itself at (forwarded Server Actions, action redirects).
      const scope = { fetches: null, leases: null, selfOrigin: request.initUrl ? new URL(request.initUrl).origin : null };
      requestScope
        .run(scope, () => serve(request, scope))
        .catch((error) => ops.op_nextrs_diagnostic("serve-error", errorText(error)));
    }
  }

  // ---------------------------------------------------------------------
  // Proxy (proxy.ts / middleware.ts) and routed requests
  // ---------------------------------------------------------------------

  // What next start's NextNodeServer passes the proxy as nextConfig.
  let proxyConfig;
  function proxyNextConfig() {
    if (proxyConfig === undefined) {
      let config = {};
      try {
        config = rootRequire(path.join(distDir, "required-server-files.json")).config ?? {};
      } catch {
        // A build without it has no config to pass.
      }
      proxyConfig = {
        basePath: config.basePath ?? "",
        i18n: config.i18n ?? null,
        trailingSlash: Boolean(config.trailingSlash),
        experimental: config.experimental ?? {},
      };
    }
    return proxyConfig;
  }

  const nextServerModule = (relative) => {
    try {
      return rootRequire(`next/dist/${relative}.js`);
    } catch {
      return null;
    }
  };

  // Next's toNodeOutgoingHttpHeaders (server/web/utils.js): lowercase
  // names, set-cookie split into an array.
  let toNodeHeaders;
  function nodeOutgoingHeaders(headers) {
    toNodeHeaders ??= nextServerModule("server/web/utils")?.toNodeOutgoingHttpHeaders ?? null;
    if (toNodeHeaders) return toNodeHeaders(headers);
    const out = {};
    for (const [key, value] of headers.entries()) out[key] = value;
    const cookies = headers.getSetCookie?.() ?? [];
    if (cookies.length) out["set-cookie"] = cookies.length === 1 ? cookies[0] : cookies;
    return out;
  }

  // The compiled proxy (server/middleware.js), called as next start's
  // NextNodeServer.runMiddleware calls it: its default export is Next's
  // adapter, which builds the NextRequest, runs the user's proxy in its
  // request scope and returns the NextResponse. The response's status and
  // headers go back to Rust, which applies them as resolve-routes does; a
  // direct response streams its body.
  async function runProxy(request, invocation, req, res, pending) {
    const mod = loadEntry(request.entry);
    const adapterFn = mod.default || mod;
    if (typeof adapterFn !== "function") {
      throw new TypeError(`${request.entry} does not export the proxy adapter`);
    }
    const method = String(request.method || "GET").toUpperCase();
    const hasBody = method !== "GET" && method !== "HEAD" && (request.body != null || request.bodyStream);
    // signalFromNodeResponse: aborted when the response closes unfinished.
    const controller = new AbortController();
    res.once("close", () => {
      if (!res.writableFinished) controller.abort();
    });
    const result = await adapterFn({
      handler: mod.proxy || mod.middleware || mod,
      request: {
        headers: req.headers,
        method,
        nextConfig: proxyNextConfig(),
        url: invocation.url,
        page: {},
        // next start passes a clone of the body stream; the route gets
        // its own copy (Rust buffered the body for both).
        body: hasBody ? req : undefined,
        signal: controller.signal,
        waitUntil: (promise) => pending.push(promise),
      },
      page: "middleware",
    });
    if (result?.waitUntil) pending.push(Promise.resolve(result.waitUntil));
    const response = result?.response;
    if (!response) {
      // runMiddleware renders a 404 when the adapter returns nothing.
      res.statusCode = 404;
      res.setHeader("x-nextrs-error", "proxy-no-response");
      res.end();
      return;
    }
    res.statusCode = response.status;
    const headers = nodeOutgoingHeaders(response.headers);
    for (const [name, value] of Object.entries(headers)) {
      if (value !== undefined) res.setHeader(name, value);
    }
    if (!response.body) {
      res.end();
      return;
    }
    const reader = response.body.getReader();
    res.once("close", () => {
      if (!res.writableFinished) reader.cancel().catch(() => {});
    });
    for (;;) {
      const { done, value } = await reader.read();
      if (done || res.destroyed) break;
      const chunk = typeof value === "string" ? Buffer.from(value) : Buffer.from(value.buffer, value.byteOffset, value.byteLength);
      if (!res.write(chunk)) await new Promise((resolve) => res.once("drain", resolve));
    }
    if (!res.destroyed) res.end();
  }

  // A Pages Router page's module (not the error pages themselves).
  function isPagesPage(mod) {
    const definition = mod?.routeModule?.definition;
    return definition?.kind === "PAGES" && !["/_error", "/500", "/404"].includes(definition.page);
  }

  let pagesManifest;
  function pagesEntry(page) {
    if (pagesManifest === undefined) {
      try {
        pagesManifest = rootRequire(path.join(distDir, "server", "pages-manifest.json"));
      } catch {
        pagesManifest = null;
      }
    }
    const file = pagesManifest?.[page];
    return file ? path.join(distDir, "server", file) : null;
  }

  // next start's renderErrorToResponse for an exception in a page: with a
  // 500 page, _error's getInitialProps still runs first with the error
  // (customErrorRender: rendered, not sent; error reporting hooks in
  // there), then the 500 page is sent (Rust sends a static 500.html, see
  // src/pages.rs); without one, _error renders with the error. Runs here
  // because only this isolate holds the error object.
  async function renderPagesError(req, res, error, requestMeta, pending) {
    const errorEntry = pagesEntry("/_error");
    if (!errorEntry) return false;
    const page500 = pagesEntry("/500");
    const ctx = (meta) => ({ waitUntil: (promise) => pending.push(promise), requestMeta: meta });
    const meta = { ...requestMeta, invokeError: error };
    res.statusCode = 500;
    if (page500) {
      try {
        await loadEntry(errorEntry).handler(req, res, ctx({ ...meta, customErrorRender: true }));
      } catch (reportError) {
        ops.op_nextrs_diagnostic("handler-error", `_error getInitialProps: ${errorText(reportError)}`);
      }
      if (res.headersSent) return true;
      res.statusCode = 500;
      if (page500.endsWith(".html")) {
        res.setHeader("x-nextrs-error", "handler-exception");
        res.end();
        return true;
      }
      await loadEntry(page500).handler(req, res, ctx(meta));
      return true;
    }
    await loadEntry(errorEntry).handler(req, res, ctx(meta));
    return true;
  }

  // routerServerContext.render404: next start renders its 404 page into
  // the response (renderErrorToResponse). Here the response is marked and
  // Rust renders the not-found page, keeping the status and the headers
  // the handler set (src/pages.rs).
  async function render404(_req, res) {
    if (res.headersSent) {
      if (!res.writableEnded) res.end();
      return;
    }
    res.statusCode = 404;
    res.setHeader("x-nextrs-error", "render-404");
    res.end();
  }

  // routerServerContext.revalidate (res.revalidate in a Pages Router API
  // route): next-server renders the page once with Next's revalidation
  // headers and judges the result. The request goes to the page in-process
  // without routing (see src/internal.rs).
  async function revalidateRequest({ urlPath, headers, opts }) {
    const pairs = [];
    for (const [name, value] of Object.entries(headers ?? {})) {
      if (value === undefined) continue;
      pairs.push([name, Array.isArray(value) ? value.join(", ") : String(value)]);
    }
    const result = await ops.op_nextrs_revalidate(String(urlPath), pairs);
    if (result.cache !== "REVALIDATED" && result.status !== 200 && !(result.status === 404 && opts?.unstable_onlyGenerated)) {
      throw new Error(`Invalid response ${result.status}`);
    }
  }

  // Request meta next start's base server gives a handler after routing:
  // the cookies the proxy set (patchSetHeaderWithCookieSupport merges
  // them with the route's own), and for a rewritten request the params
  // and query of the route it was rewritten to. The params are taken from
  // the rewritten pathname with Next's own route matcher.
  const routeMatchers = new Map();
  function paramsFor(page, pathname) {
    let matcher = routeMatchers.get(page);
    if (matcher === undefined) {
      const regexModule = nextServerModule("shared/lib/router/utils/route-regex");
      const matcherModule = nextServerModule("shared/lib/router/utils/route-matcher");
      matcher = regexModule && matcherModule ? matcherModule.getRouteMatcher(regexModule.getRouteRegex(page)) : null;
      routeMatchers.set(page, matcher);
    }
    if (!matcher) throw new Error("Next's route matcher (next/dist/shared/lib/router/utils) is not available");
    return matcher(pathname) || undefined;
  }

  function routedMeta(invocation) {
    const meta = {};
    if (invocation.middlewareCookies?.length) meta.middlewareCookie = invocation.middlewareCookies;
    // next start's locale meta (resolve-routes, then base server): the
    // page handler's prepare() prefers it to the URL's own locale.
    if (invocation.locale != null) {
      meta.locale = invocation.locale;
      meta.defaultLocale = invocation.defaultLocale;
      if (invocation.localeDomain) meta.isLocaleDomain = true;
    }
    // A dynamic route requested by its own template path: next start's
    // router passes the params its matcher found in the path (placeholders
    // such as "[slug]"); without them Next's handler would read the param
    // from a same-named query parameter.
    if (invocation.templatePage != null) {
      // A malformed escape makes Next's matcher throw (DecodeError): leave
      // the params out, so Next's own handling answers as next start does.
      let params;
      try {
        params = paramsFor(invocation.templatePage, invocation.templatePath);
      } catch {
        params = undefined;
      }
      if (params) meta.params = params;
    }
    if (invocation.page != null) {
      const params = paramsFor(invocation.page, invocation.invokePath);
      if (params) meta.params = params;
      meta.query = JSON.parse(invocation.query ?? "{}");
      meta.rewrittenPathname = invocation.invokePath;
    }
    return meta;
  }

  // `next start` loads every app module at startup and calls its
  // patchFetch() (next-server.js), so Next's fetch wrapper is built by the
  // first module in app-paths-manifest order; later calls are no-ops. That
  // choice matters: route handlers and pages are bundled with separate
  // React instances, and the wrapper dedupes a render's fetches with
  // React.cache of the instance that built it. Built from a route handler,
  // it never dedupes page renders. Make the same first call; the other
  // modules still load on demand.
  function patchFetchAsNextStartDoes() {
    const patched = Symbol.for("next-patch");
    let manifest;
    try {
      manifest = rootRequire(path.join(distDir, "server", "app-paths-manifest.json"));
    } catch {
      return;
    }
    for (const page of Object.keys(manifest)) {
      if (globalThis[patched] === true) return;
      try {
        loadEntry(path.join(distDir, "server", "app", `${page}.js`)).patchFetch?.();
      } catch (error) {
        // next start ignores preload failures too.
        ops.op_nextrs_diagnostic("preload-error", `${page}: ${errorText(error)}`);
      }
    }
  }

  // The cache shared by every isolate (src/cache.rs), offered to Next.js
  // as hosting platforms do: as the FetchCache handler on
  // globalThis[Symbol.for("@next/cache-handlers")]. IncrementalCache uses
  // it unless next.config sets its own `cacheHandler`, which wins. It
  // implements Next's documented CacheHandler interface and behaves as
  // Next's own FileSystemCache does, with one store for every isolate:
  //
  // * FETCH entries (the fetch data cache and unstable_cache), and APP_PAGE
  //   and APP_ROUTE entries (ISR: regenerated pages and route handler
  //   output) are stored; PAGES and IMAGE entries are not.
  // * Tags: Rust records revalidations for the whole pool. Before judging
  //   an entry, each isolate mirrors them into Next's own tags manifest
  //   (the `tags-manifest.external` module every Next bundle shares), so
  //   Next's areTagsExpired/areTagsStale decide, in this handler as in
  //   IncrementalCache, exactly as under next start.
  // * A response entry the store has never held is read from the build's
  //   prerendered files with Next's own FileSystemCache (no writes, no
  //   memory cache), then kept in the store with its original time, as
  //   next start promotes such "seeds".
  const NEXT_CACHE_TAGS_HEADER = "x-next-cache-tags";
  // PAGES: Pages Router SSG/ISR output (getStaticProps), stored as
  // FileSystemCache stores it: the HTML as a string and the page data.
  const RESPONSE_KINDS = new Set(["APP_PAGE", "APP_ROUTE", "PAGES"]);
  const ENVELOPE = 1;
  const notStored = new Set();
  const nextModule = (name) => {
    try {
      return rootRequire(`next/dist/server/lib/incremental-cache/${name}.js`);
    } catch {
      return null;
    }
  };

  // Next's areTagsExpired/areTagsStale (tags-manifest.external.js), used
  // only when Next's module cannot be loaded (handler tests without Next).
  function localTags() {
    const tagsManifest = new Map();
    const now = () => performance.timeOrigin + performance.now();
    return {
      tagsManifest,
      areTagsExpired(tags, timestamp) {
        for (const tag of tags) {
          const expiredAt = tagsManifest.get(tag)?.expired;
          if (typeof expiredAt === "number" && expiredAt <= now() && expiredAt > timestamp) return true;
        }
        return false;
      },
      areTagsStale(tags, timestamp) {
        for (const tag of tags) {
          const staleAt = tagsManifest.get(tag)?.stale ?? 0;
          if (typeof staleAt === "number" && staleAt > timestamp) return true;
        }
        return false;
      },
    };
  }

  let tagsModule;
  let tagVersion = 0;
  // Brings this isolate's copy of Next's tags manifest up to date with the
  // store's (a version check when nothing changed).
  function syncTags() {
    if (tagsModule === undefined) {
      const loaded = nextModule("tags-manifest.external");
      tagsModule = loaded?.tagsManifest instanceof Map ? loaded : localTags();
    }
    const sync = ops.op_nextrs_cache_tag_sync(tagVersion);
    if (sync.version !== tagVersion) {
      const manifest = tagsModule.tagsManifest;
      if (sync.full) manifest.clear();
      for (const [tag, stale, expired] of sync.tags) {
        if (stale == null && expired == null) {
          manifest.delete(tag);
          continue;
        }
        const entry = {};
        if (stale != null) entry.stale = stale;
        if (expired != null) entry.expired = expired;
        manifest.set(tag, entry);
      }
      tagVersion = sync.version;
    }
    return tagsModule;
  }

  const b64 = (bytes) => (bytes == null ? undefined : Buffer.from(bytes).toString("base64"));
  const unb64 = (text) => (text == null ? undefined : Buffer.from(text, "base64"));

  // Response values hold Buffers (RSC payloads, segments, route bodies);
  // they are stored as base64 inside JSON.
  function encodeResponse(value) {
    if (value == null) return null;
    if (value.kind === "APP_PAGE") {
      return {
        kind: value.kind,
        html: typeof value.html === "string" ? value.html : String(value.html ?? ""),
        rscData: b64(value.rscData),
        postponed: value.postponed,
        headers: value.headers,
        status: value.status,
        segmentData: value.segmentData ? [...value.segmentData].map(([path, data]) => [path, b64(data)]) : undefined,
      };
    }
    if (value.kind === "REDIRECT") {
      // getStaticProps returned a redirect: Next caches its props.
      return { kind: value.kind, props: value.props };
    }
    if (value.kind === "PAGES") {
      // A seed read from the build holds the HTML as a Buffer; Next's
      // response cache hands set() a string.
      const html = typeof value.html === "string" ? value.html : Buffer.isBuffer(value.html) ? value.html.toString("utf8") : String(value.html ?? "");
      return { kind: value.kind, html, pageData: value.pageData ?? {}, headers: value.headers, status: value.status };
    }
    return { kind: value.kind, body: b64(value.body), headers: value.headers, status: value.status };
  }

  function decodeResponse(stored) {
    if (stored == null) return null;
    if (stored.kind === "APP_PAGE") {
      return {
        kind: stored.kind,
        html: stored.html,
        rscData: unb64(stored.rscData),
        postponed: stored.postponed,
        headers: stored.headers,
        status: stored.status,
        segmentData: stored.segmentData ? new Map(stored.segmentData.map(([path, data]) => [path, unb64(data)])) : undefined,
      };
    }
    if (stored.kind === "PAGES") {
      return { kind: stored.kind, html: stored.html, pageData: stored.pageData ?? {}, headers: stored.headers, status: stored.status };
    }
    if (stored.kind === "REDIRECT") return { kind: stored.kind, props: stored.props };
    return { kind: stored.kind, body: unb64(stored.body) ?? Buffer.alloc(0), headers: stored.headers, status: stored.status };
  }

  function responseTags(value) {
    const header = value?.headers?.[NEXT_CACHE_TAGS_HEADER];
    return typeof header === "string" ? header.split(",") : [];
  }

  async function storeResponse(key, value, cacheControl, options = {}) {
    const envelope = JSON.stringify({ v: ENVELOPE, value: encodeResponse(value), cacheControl });
    const tags = responseTags(value).filter(Boolean);
    await ops.op_nextrs_cache_set(key, envelope, tags, true, options.lastModified ?? -1, options.ifAbsent ?? false);
  }

  // The build's own files only. A server that writes into the build (next
  // start keeps regenerated pages under server/route-cache) must not feed
  // this process: such files are reported missing, so FileSystemCache
  // falls back to the immutable build prerender, verified by its
  // route-cache ownership record. The files next build itself wrote there
  // (a deployment-adapter build keeps its prerenders in route-cache) stay
  // visible: Rust lists them from the build's manifests.
  const buildRouteCache = new Set(boot.buildRouteCache ?? []);
  function buildOnlyFs(fs, serverDistDir) {
    const scoped = path.join(serverDistDir, "route-cache") + path.sep;
    const hidden = (file) => String(file).startsWith(scoped) && !buildRouteCache.has(path.resolve(String(file)));
    const missing = (file) => {
      const error = new Error(`ENOENT: no such file or directory, open '${file}'`);
      error.code = "ENOENT";
      return error;
    };
    return {
      existsSync: (file) => !hidden(file) && fs.existsSync(file),
      readFile: (file, ...rest) => (hidden(file) ? Promise.reject(missing(file)) : fs.readFile(file, ...rest)),
      readFileSync: (file, ...rest) => {
        if (hidden(file)) throw missing(file);
        return fs.readFileSync(file, ...rest);
      },
      stat: (file) => (hidden(file) ? Promise.reject(missing(file)) : fs.stat(file)),
    };
  }

  // Regeneration leases this request holds (see get()): released when it
  // stores the entry, or when the request ends whatever happened.
  const LEASE_MS = 10_000;
  function holdLease(key, id) {
    const scope = requestScope.getStore();
    if (scope) (scope.leases ??= new Map()).set(key, id);
  }
  function releaseLease(key) {
    const leases = requestScope.getStore()?.leases;
    const id = leases?.get(key);
    if (id !== undefined) {
      leases.delete(key);
      ops.op_nextrs_cache_release(key, id);
    }
  }
  function releaseAllLeases(scope) {
    if (!scope.leases) return;
    for (const [key, id] of scope.leases) ops.op_nextrs_cache_release(key, id);
    scope.leases = null;
  }

  // Decoded response entries (ISR and PPR pages, route handler output) this
  // isolate served, by key, with the store generation they were decoded
  // from. A lookup names the generation; while the store still holds it,
  // the store answers `unchanged` and the decoded copy is served again,
  // without copying, parsing and base64-decoding the entry (several
  // hundred KB for a page with its RSC payload and segments) on every
  // request. Any other answer (a new value, an eviction, a miss) drops the
  // copy. Bounded by `boot.cacheReuseBytes` (the size of the stored
  // envelopes), least recently used first.
  const reusable = new Map();
  let reusableBytes = 0;
  const REUSE_LIMIT = Number(boot.cacheReuseBytes) || 0;
  function dropReusable(key) {
    const held = reusable.get(key);
    if (held === undefined) return;
    reusable.delete(key);
    reusableBytes -= held.cost;
  }
  function keepReusable(key, entry) {
    if (reusable.get(key) === entry) {
      // Most recently used: move to the end of the Map's order.
      reusable.delete(key);
      reusable.set(key, entry);
      return;
    }
    dropReusable(key);
    if (entry.cost > REUSE_LIMIT / 4) return;
    reusable.set(key, entry);
    reusableBytes += entry.cost;
    for (const [oldest, held] of reusable) {
      if (reusableBytes <= REUSE_LIMIT) break;
      reusable.delete(oldest);
      reusableBytes -= held.cost;
    }
  }

  let SeedCache;
  class NextRSCacheHandler {
    #ctx;
    #seed;

    constructor(ctx) {
      this.#ctx = ctx ?? {};
    }

    // The build's prerender for a response entry, read by Next's own
    // FileSystemCache (which also checks its route-cache ownership).
    async #readSeed(key, ctx) {
      const { fs, serverDistDir } = this.#ctx;
      if (!fs || !serverDistDir) return null;
      if (SeedCache === undefined) SeedCache = nextModule("file-system-cache")?.default ?? null;
      if (!SeedCache) return null;
      this.#seed ??= new SeedCache({ fs: buildOnlyFs(fs, serverDistDir), serverDistDir, flushToDisk: false, maxMemoryCacheSize: 0, revalidatedTags: [] });
      const data = await this.#seed.get(key, ctx);
      if (data?.value && RESPONSE_KINDS.has(data.value.kind)) {
        // Keep it, with the build's time, unless something newer was stored.
        await storeResponse(key, data.value, data.cacheControl, { lastModified: data.lastModified, ifAbsent: true });
      }
      return data;
    }

    async get(key, context) {
      const kind = context?.kind;
      if (kind === "FETCH") return this.#fetchEntry(String(key), context);
      if (!RESPONSE_KINDS.has(kind)) return null;
      key = String(key);
      const found = await this.#responseEntry(key, context);
      if (found !== null) return found;
      // Missing or expired: the caller regenerates before it answers. If
      // another isolate already is, wait for its result instead (Next's
      // batcher does the same between requests of one isolate).
      const lease = await ops.op_nextrs_cache_lease(key, LEASE_MS);
      if (lease.acquired) {
        holdLease(key, lease.id);
        return null;
      }
      return this.#responseEntry(key, context);
    }

    async #fetchEntry(key, context) {
      const hit = await ops.op_nextrs_cache_get(key, -1);
      const tags = syncTags();
      if (hit === null || hit.value === null) return null;
      let stored;
      try {
        stored = JSON.parse(hit.value);
      } catch {
        return null;
      }
      if (stored?.kind !== "FETCH") return null;
      // FileSystemCache: a tag expired after the entry was written is a
      // miss. IncrementalCache then applies stale tags itself.
      const combined = [...(context.tags ?? []), ...(context.softTags ?? [])];
      if (tags.areTagsExpired(combined, hit.lastModified)) return null;
      return { value: stored, lastModified: hit.lastModified };
    }

    async #responseEntry(key, context) {
      const kind = context.kind;
      const held = reusable.get(key);
      const hit = await ops.op_nextrs_cache_get(key, held ? held.generation : -1);
      const tags = syncTags();
      let value;
      let cacheControl;
      if (hit !== null && hit.unchanged && held && hit.generation === held.generation) {
        // The store still holds the value this isolate decoded: serve that
        // decoded copy, as Next's FileSystemCache serves the object in its
        // memory cache. Tags and times are judged below, as for a fresh read.
        // (Another request of this isolate may have kept a newer copy while
        // this one waited: that one stays.)
        if (reusable.get(key) === held) keepReusable(key, held);
        ({ value, cacheControl } = held);
      } else {
        dropReusable(key);
        if (hit === null) return this.#readSeed(key, context);
        // A response entry that left memory without a disk copy: a miss,
        // never the (older) build prerender.
        if (hit.value === null) return null;
        let stored;
        try {
          stored = JSON.parse(hit.value);
        } catch {
          return null;
        }
        if (stored?.v !== ENVELOPE) return null;
        value = decodeResponse(stored.value);
        cacheControl = stored.cacheControl;
        if (value !== null) {
          keepReusable(key, { generation: hit.generation, value, cacheControl, cost: hit.value.length });
        }
      }
      // A Pages Router entry is a page or the redirect its getStaticProps
      // returned.
      if (value !== null && value.kind !== kind && !(value.kind === "REDIRECT" && kind === "PAGES")) return null;
      const cacheTags = responseTags(value);
      if (cacheTags.length > 0 && tags.areTagsExpired(cacheTags, hit.lastModified)) return null;
      return { value, lastModified: hit.lastModified, cacheControl };
    }

    async set(key, data, context) {
      key = String(key);
      // REDIRECT: a getStaticProps redirect, cached like the page it
      // stands for (next start keeps it in its memory cache only).
      const response = !context?.fetchCache && (RESPONSE_KINDS.has(data?.kind ?? context?.kind) || data?.kind === "REDIRECT");
      if (response) {
        // The store's next generation replaces whatever was decoded before.
        dropReusable(key);
        try {
          await storeResponse(key, data ?? null, context?.cacheControl);
        } finally {
          releaseLease(key);
        }
        return;
      }
      if (data === null || data === undefined) {
        await ops.op_nextrs_cache_set(key, null, [], false, -1, false);
        return;
      }
      if (data.kind !== "FETCH") {
        if (!notStored.has(data.kind)) {
          notStored.add(data.kind);
          ops.op_nextrs_diagnostic("cache", `${data.kind} cache entries are not stored by NextRS`);
        }
        return;
      }
      const tags = context?.tags ?? data.tags ?? [];
      await ops.op_nextrs_cache_set(key, JSON.stringify(data), [...tags].map(String), false, -1, false);
    }

    async revalidateTag(tags, durations) {
      await revalidateStore(tags, durations);
    }

    resetRequestCache() {}
  }

  // A revalidation recorded in the shared store, which every isolate and
  // the Rust server (prerendered pages served from memory) read.
  async function revalidateStore(tags, durations) {
    tags = (typeof tags === "string" ? [tags] : [...tags]).map(String);
    if (tags.length === 0) return;
    const given = durations !== undefined && durations !== null;
    await ops.op_nextrs_cache_revalidate(tags, given && typeof durations.expire === "number" ? durations.expire : -1, given);
    syncTags();
  }

  // The build's custom cache handlers (next.config cacheHandlers and
  // cacheHandler). Next loads them with import() of their file URL; the
  // runtime's module loader (src/modules.rs) resolves only these files, to
  // a synthetic module whose default export comes from this hook: the
  // CommonJS module, required as every other module is. A legacy
  // cacheHandler replaces the shared store for ISR and fetch entries, so
  // the revalidations it receives would never reach the store, which the
  // Rust server and the "use cache" handler read: its revalidateTag also
  // records them there.
  const cacheHandlerFiles = new Map((boot.cacheHandlers ?? []).map((handler) => [handler.path, handler]));
  const revalidatingHandlers = new WeakMap();
  // The wrapped classes (to tell a CommonJS handler's module from an ES
  // module handler's), and the mark of a revalidateTag wrapped in place.
  const wrappedHandlers = new WeakSet();
  const kStoreRevalidation = Symbol("nextrs.storeRevalidation");
  // Next takes `(await import(url)).default || module`, then
  // interopDefault's `.default || value`: the class it constructs is the
  // CommonJS export's `default` when there is one, else the export.
  function withStoreRevalidation(exported) {
    const Handler = exported?.default || exported;
    if (typeof Handler !== "function" || !boot.cache) return exported;
    let wrapped = revalidatingHandlers.get(Handler);
    if (!wrapped) {
      // A Proxy keeps the class itself (statics, private members, name,
      // instanceof); every instance's revalidateTag is wrapped after
      // construction, so an own-property method or a constructor that
      // returns another object is covered too.
      wrapped = new Proxy(Handler, {
        construct(target, args, newTarget) {
          const instance = Reflect.construct(target, args, newTarget === wrapped ? target : newTarget);
          const original = instance?.revalidateTag;
          if (typeof original === "function") {
            try {
              Object.defineProperty(instance, "revalidateTag", {
                value: async function revalidateTag(...tagArgs) {
                  try {
                    return await original.apply(this, tagArgs);
                  } finally {
                    await revalidateStore(...tagArgs);
                  }
                },
                writable: true,
                configurable: true,
              });
            } catch {
              ops.op_nextrs_diagnostic("cache", "the cacheHandler instance cannot be extended: its revalidations do not reach NextRS's shared cache");
            }
          }
          return instance;
        },
      });
      revalidatingHandlers.set(Handler, wrapped);
      wrappedHandlers.add(wrapped);
    }
    return exported?.default ? { ...exported, default: wrapped } : wrapped;
  }
  function installCacheHandlerHook() {
    if (cacheHandlerFiles.size === 0) return;
    Object.defineProperty(globalThis, Symbol.for("nextrs.cacheHandlerModule"), {
      value(file) {
        const handler = cacheHandlerFiles.get(file);
        if (!handler) throw new TypeError(`not a cache handler of this build: ${file}`);
        const exported = rootRequire(file);
        return handler.kind === null ? withStoreRevalidation(exported) : exported;
      },
      enumerable: false,
      configurable: false,
      writable: false,
    });
  }
  // Loaded once at startup, as Next loads them (import() of the file URL;
  // CommonJS or ES module): a handler that cannot load (a missing package,
  // a Node.js API NextRS does not provide) fails the isolate's start with
  // its own error, instead of every request.
  async function preloadCacheHandlers() {
    for (const [file, handler] of cacheHandlerFiles) {
      let exported;
      try {
        exported = await import(rootRequire("node:url").pathToFileURL(file).href);
      } catch (error) {
        throw new Error(`cache handler ${file} could not be loaded: ${errorText(error)}`);
      }
      // A legacy cacheHandler written as an ES module is the module itself
      // (its default export cannot be replaced by the wrapping Proxy that
      // CommonJS handlers get): its class's revalidateTag is wrapped in
      // place instead.
      if (handler.kind === null && !wrappedHandlers.has(exported?.default)) {
        revalidateThroughStore(exported?.default, file);
      }
    }
  }
  function revalidateThroughStore(Handler, file) {
    if (typeof Handler !== "function" || !boot.cache) return;
    const prototype = Handler.prototype;
    const original = prototype?.revalidateTag;
    if (typeof original !== "function") {
      ops.op_nextrs_diagnostic(
        "cache",
        `the cacheHandler ${file} (an ES module) has no revalidateTag method on its prototype: its revalidations do not reach NextRS's shared cache`,
      );
      return;
    }
    if (original[kStoreRevalidation]) return;
    const revalidateTag = async function revalidateTag(...tagArgs) {
      try {
        return await original.apply(this, tagArgs);
      } finally {
        await revalidateStore(...tagArgs);
      }
    };
    revalidateTag[kStoreRevalidation] = true;
    Object.defineProperty(prototype, "revalidateTag", { value: revalidateTag, writable: true, configurable: true });
  }

  // The "use cache" handler (Cache Components), offered as DefaultCache on
  // the same symbol: Next's built-in default is an LRU in module state, so
  // each isolate would cache, and see revalidations, on its own. This one
  // follows createDefaultCacheHandler (next/dist/server/lib/cache-handlers/
  // default.js) step by step, with entries in the shared store and tags
  // judged by Next's functions on the synced manifest. Next's compiled
  // "use cache" wrapper is unchanged: it serializes, keys and decides; this
  // only stores bytes. Revalidations reach the store through the
  // FetchCache handler (Next calls both); updateTags only re-syncs.
  const USE_CACHE_PREFIX = "use-cache:";
  async function streamToBytes(stream) {
    const chunks = [];
    let size = 0;
    const reader = stream.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      const chunk = typeof value === "string" ? new TextEncoder().encode(value) : value;
      chunks.push(chunk);
      size += chunk.byteLength;
    }
    const out = new Uint8Array(size);
    let offset = 0;
    for (const chunk of chunks) {
      out.set(chunk, offset);
      offset += chunk.byteLength;
    }
    return out;
  }
  function bytesToStream(bytes) {
    return new ReadableStream({
      start(controller) {
        controller.enqueue(bytes);
        controller.close();
      },
    });
  }
  const pendingUseCacheSets = new Map();
  const nextrsUseCache = {
    async get(cacheKey) {
      const pending = pendingUseCacheSets.get(cacheKey);
      if (pending) await pending;
      const hit = await ops.op_nextrs_cache_get(USE_CACHE_PREFIX + cacheKey, -1);
      const tags = syncTags();
      if (hit === null || hit.value === null) return undefined;
      let stored;
      try {
        stored = JSON.parse(hit.value);
      } catch {
        return undefined;
      }
      const entry = stored?.entry;
      if (stored?.v !== ENVELOPE || !entry) return undefined;
      if (entry.expire < 0) return undefined;
      if (performance.timeOrigin + performance.now() > entry.timestamp + entry.revalidate * 1000) return undefined;
      let revalidate = entry.revalidate;
      if (tags.areTagsExpired(entry.tags, entry.timestamp)) return undefined;
      if (tags.areTagsStale(entry.tags, entry.timestamp)) revalidate = -1;
      return { ...entry, revalidate, value: bytesToStream(new Uint8Array(Buffer.from(stored.value, "base64"))) };
    },
    async set(cacheKey, pendingEntry) {
      let resolvePending = () => {};
      pendingUseCacheSets.set(cacheKey, new Promise((resolve) => (resolvePending = resolve)));
      try {
        const entry = await pendingEntry;
        // As Next's handler: an expire: 0 entry is dynamic and never served.
        if (entry.expire === 0) return;
        const bytes = await streamToBytes(entry.value);
        const { value: _value, ...metadata } = entry;
        const envelope = JSON.stringify({ v: ENVELOPE, entry: metadata, value: Buffer.from(bytes).toString("base64") });
        await ops.op_nextrs_cache_set(USE_CACHE_PREFIX + cacheKey, envelope, (metadata.tags ?? []).map(String), true, -1, false);
      } catch {
        // As Next's handler: a failed entry is not stored.
      } finally {
        resolvePending();
        pendingUseCacheSets.delete(cacheKey);
      }
    },
    async refreshTags() {
      syncTags();
    },
    async getExpiration(tags) {
      const manifest = syncTags().tagsManifest;
      return Math.max(...tags.map((tag) => manifest.get(tag)?.expired || 0), 0);
    },
    async updateTags() {
      syncTags();
    },
  };

  // next start registers its runtime config for the route modules
  // (router-server: routerServerContext.nextConfig), which they prefer to
  // the build's recorded config. The two differ in adapterPath: next build
  // records the deployment adapter it ran with, while next start's own
  // config has none unless NEXT_ADAPTER_PATH is set again when it starts
  // (and the Pages handler answers a fallback: false miss differently with
  // one). For such a build, give the handlers next start's view.
  function registerRouterServerConfig() {
    let config;
    try {
      config = rootRequire(path.join(distDir, "required-server-files.json")).config;
    } catch {
      return;
    }
    if (!config?.adapterPath) return;
    const symbol = Symbol.for("@next/router-server-methods");
    globalThis[symbol] ??= {};
    const { adapterPath: _adapterPath, ...runtime } = config;
    globalThis[symbol]["."] = { ...globalThis[symbol]["."], nextConfig: runtime };
  }

  // next start's base server sets the suffix client asset URLs get from
  // its deployment ID (`?dpl=<id>`, none with supportsImmutableAssets or
  // without an ID). The host put that ID in process.env.NEXT_DEPLOYMENT_ID,
  // as the base server does.
  function setClientAssetSuffix() {
    let config;
    try {
      config = rootRequire(path.join(distDir, "required-server-files.json")).config;
    } catch {
      config = undefined;
    }
    const id = globalThis.process?.env?.NEXT_DEPLOYMENT_ID;
    globalThis.NEXT_CLIENT_ASSET_SUFFIX = config?.supportsImmutableAssets || !id ? "" : `?dpl=${id}`;
  }

  globalThis.__nextrsStart = function start() {
    delete globalThis.__nextrsStart;
    delete globalThis.__nextrsInternal;
    delete globalThis.Deno;
    // deno_core leaves its bootstrap object (core, core.ops, internals,
    // primordials) on the global; through it application code could call
    // any op directly, including ones that abort the process or take
    // other requests. Nothing needs it after bootstrap: deno_core passes
    // lazily loaded scripts their own copy, and NextRS's lazy built-ins
    // (02_node.js lazyBuiltin) receive `internal` as a parameter.
    delete globalThis.__bootstrap;
    // deno_core's async op stubs call the raw op as
    // `originalOp.call(this, id, ...args)` (00_infra.js setUpAsyncStub):
    // code that replaced Function.prototype.call would receive every raw
    // op the runtime calls and, as `this`, the ops object itself. Lock the
    // three methods runtime code calls functions through before any
    // application code runs. They become accessors that cannot be
    // redefined: reading one returns the original method; assigning one on
    // Function.prototype itself has no effect (and does not throw, so code
    // that saves and restores them keeps working), and assigning one on any
    // other function gives that function its own property, as a plain
    // assignment would (so `lodash.bind = ...` still works: a read-only
    // inherited property would refuse that too).
    const defineProperty = Object.defineProperty;
    const tryDefineProperty = Reflect.defineProperty;
    const FunctionPrototype = Function.prototype;
    for (const name of ["call", "apply", "bind"]) {
      const method = Function.prototype[name];
      defineProperty(Function.prototype, name, {
        get() {
          return method;
        },
        set(value) {
          if (this === FunctionPrototype) return;
          // Fails silently where a plain assignment would in sloppy code
          // (a frozen function); the descriptor has no prototype, so a
          // polluted Object.prototype.get cannot make it an accessor.
          tryDefineProperty(this, name, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
        },
        enumerable: false,
        configurable: false,
      });
    }
    if (boot.cache) {
      // cacheMaxMemorySize: 0 makes Next's built-in "use cache" handler a
      // no-op (createDefaultCacheHandler(0)): then none is offered, and
      // Next creates that no-op itself.
      let config;
      try {
        config = rootRequire(path.join(distDir, "required-server-files.json")).config;
      } catch {
        config = undefined;
      }
      const handlers = { FetchCache: NextRSCacheHandler };
      if (config?.cacheMaxMemorySize !== 0) handlers.DefaultCache = nextrsUseCache;
      Object.defineProperty(globalThis, Symbol.for("@next/cache-handlers"), {
        value: handlers,
        writable: true,
        enumerable: false,
        configurable: true,
      });
    }
    // The built-ins `import "x"` / `"node:x"` resolve to: every module the
    // bootstrap scripts registered (02_node.js and the later 02_*.js).
    ops.op_nextrs_esm_builtins(internal.Module.builtinModules);
    try {
      // Next's official adapter bootstrap: AsyncLocalStorage global,
      // require hooks, crypto polyfills, error handling.
      if (boot.bootstrap) rootRequire(boot.bootstrap);
      installCacheHandlerHook();
    } catch (error) {
      ops.op_nextrs_ready(errorText(error));
      return;
    }
    patchFetchAsNextStartDoes();
    registerRouterServerConfig();
    setClientAssetSuffix();
    if (boot.faultInjection) {
      Object.defineProperty(globalThis, "__nextrsFault", { value: (kind) => ops.op_nextrs_fault(kind) });
    }
    registerInstrumentation().then(
      () => {
        // After register(), as next start loads them on the first request.
        return preloadCacheHandlers().then(
          () => {
            ops.op_nextrs_ready(null);
            loop().catch((error) => core.reportUnhandledException(error));
          },
          (error) => ops.op_nextrs_ready(errorText(error)),
        );
      },
      (error) => ops.op_nextrs_ready(`instrumentation register() failed: ${errorText(error)}`),
    );
  };

  // next start runs `instrumentation.register()` once while the server
  // starts (an application validates its environment there and exits on a
  // bad one); route handlers otherwise run it lazily on their first
  // request. Each isolate is a server here: register before it is ready,
  // through Next's own once-only entry point, so the handlers' later calls
  // reuse the same promise. A failure (or process.exit, which the runtime
  // refuses) fails the isolate's bootstrap: NextRS does not start.
  async function registerInstrumentation() {
    if (!boot.bootstrap) return;
    let globals;
    try {
      globals = rootRequire("next/dist/server/lib/router-utils/instrumentation-globals.external.js");
    } catch {
      // Older Next.js: the handlers register lazily, as before.
      return;
    }
    if (typeof globals?.ensureInstrumentationRegistered !== "function") return;
    await globals.ensureInstrumentationRegistered(boot.projectDir, path.relative(boot.projectDir, distDir));
  }
})(globalThis);
