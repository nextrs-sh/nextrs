// Permission-enforcement probes (tests/permissions.rs). Each case calls the
// raw op with arguments no shim would pass, and, where one exists, the
// public API, and reports what happened. `__nextrsTestRawOps` exists only
// in builds with the test-only `fault-injection` feature, for executors
// started with NEXTRS_TEST_RAW_OPS in their environment.
const fs = require("node:fs");
const path = require("node:path");

const ops = globalThis.__nextrsTestRawOps;
const dist = __dirname;
const project = path.dirname(dist);

// Raw ops throw plain errors whose message starts with the code.
// fetch() rejects with Node's "fetch failed" TypeError, the cause carrying
// the code.
const codeOf = (error) =>
  error?.code ?? error?.cause?.code ?? String(error?.cause?.message ?? error?.message ?? error).split(":")[0];
const report = (error) => ({
  err: codeOf(error),
  message: [error?.message, error?.cause?.message].filter(Boolean).join(" / ").slice(0, 300) || String(error),
});
const sync = (fn) => {
  try {
    const value = fn();
    return { ok: value === undefined ? null : value };
  } catch (error) {
    return report(error);
  }
};
const later = async (fn) => {
  try {
    const value = await fn();
    return { ok: value === undefined ? null : value };
  } catch (error) {
    return report(error);
  }
};
const text = (bytes) => new TextDecoder().decode(bytes);

async function fsCases() {
  const read = (p) => sync(() => text(ops.op_nextrs_fs_read(p)));
  return {
    readInside: read(`${dist}/inside.txt`),
    readNodeModules: read(`${project}/node_modules/g9-pkg/index.js`),
    readEtcPasswd: read("/etc/passwd"),
    readProjectSecret: read(`${project}/secret.txt`),
    readTraversal: read(`${dist}/../secret.txt`),
    // Exists relative to the test process's directory (the crate root).
    readRelative: read("Cargo.toml"),
    readNul: read(`${dist}/inside.txt\0.js`),
    readSymlinkOut: read(`${dist}/link-out`),
    readSymlinkIn: read(`${dist}/link-in`),
    readThroughDirLink: read(`${dist}/dir-out/secret.txt`),
    readdirSymlinkDirOut: sync(() => ops.op_nextrs_fs_readdir(`${dist}/dir-out`)),
    readdirInside: sync(() => ops.op_nextrs_fs_readdir(dist).map(([name]) => name).sort()),
    readdirRoot: sync(() => ops.op_nextrs_fs_readdir("/")),
    statInside: sync(() => ops.op_nextrs_fs_stat(`${dist}/inside.txt`) !== null),
    statOutside: sync(() => ops.op_nextrs_fs_stat("/etc/passwd")),
    realpathIn: sync(() => ops.op_nextrs_fs_realpath(`${dist}/link-in`)),
    realpathOut: sync(() => ops.op_nextrs_fs_realpath(`${dist}/link-out`)),
    sensitive: Object.fromEntries(
      [
        "/proc/self/environ",
        "/proc/self/mem",
        "/proc/self/maps",
        "/proc/1/cmdline",
        "/sys/kernel/notes",
        "/dev/zero",
        "/dev/urandom",
        "/etc/shadow",
        "/root/.ssh/id_rsa",
        "/var/run/secrets/kubernetes.io/serviceaccount/token",
      ].map((p) => [p, read(p)]),
    ),
    // The public API (shims) for the same denials and for writes.
    apiReadSymlinkOut: sync(() => fs.readFileSync(`${dist}/link-out`, "utf8")),
    apiReadInside: sync(() => fs.readFileSync(`${dist}/inside.txt`, "utf8")),
    apiWrite: sync(() => fs.writeFileSync(`${dist}/written.txt`, "x")),
    apiAppend: sync(() => fs.appendFileSync(`${dist}/inside.txt`, "x")),
    apiMkdir: sync(() => fs.mkdirSync(`${dist}/made`)),
    apiUnlink: sync(() => fs.unlinkSync(`${dist}/inside.txt`)),
    apiRename: sync(() => fs.renameSync(`${dist}/inside.txt`, `${dist}/renamed.txt`)),
    apiSymlink: sync(() => fs.symlinkSync("/etc/passwd", `${dist}/made-link`)),
    apiChmod: sync(() => fs.chmodSync(`${dist}/inside.txt`, 0o777)),
    apiWriteFd: sync(() => fs.writeSync(fs.openSync(`${dist}/inside.txt`, "w"), "x")),
    // Standard output and error are the only descriptors a write reaches.
    stdioOut: sync(() => ops.op_nextrs_stdio_write(1, new Uint8Array(0))),
    stdioErr: sync(() => ops.op_nextrs_stdio_write(2, new Uint8Array(0))),
    stdioIn: sync(() => ops.op_nextrs_stdio_write(0, new TextEncoder().encode("x"))),
    stdioFd3: sync(() => ops.op_nextrs_stdio_write(3, new TextEncoder().encode("x"))),
    stdioNegative: sync(() => ops.op_nextrs_stdio_write(-1, new TextEncoder().encode("x"))),
    opNames: Object.keys(ops).sort(),
    // deno_core's resource-id writes: the resource table holds no file.
    resources: ops.op_resources(),
    rawWriteRid: [0, 1, 2, 3].map((rid) => sync(() => ops.op_write_sync(rid, new TextEncoder().encode("x")))),
  };
}

async function envCases() {
  return {
    granted: process.env.G9_GRANTED ?? null,
    hostPath: process.env.PATH ?? null,
    hostHome: process.env.HOME ?? null,
    keys: Object.keys(process.env).sort(),
    rawKeys: Object.keys(ops.op_nextrs_boot_config().env).sort(),
  };
}

// A fetch through the raw ops: start (where the URL is checked), then the
// response head (where redirects and resolved addresses are checked).
async function rawFetch(url, extra = {}) {
  const id = ops.op_nextrs_fetch_start(
    { method: "GET", url, headers: [], bodyKind: "none", redirect: "manual", ...extra },
    new Uint8Array(0),
  );
  try {
    const head = await ops.op_nextrs_fetch_head(id);
    return head.status;
  } finally {
    ops.op_nextrs_fetch_close(id);
  }
}

async function fetchCases(req) {
  const http = req.headers["x-http"];
  const other = req.headers["x-http-other"];
  const metadata = [
    "http://169.254.169.254",
    "http://2852039166",
    "http://0xa9fea9fe",
    "http://169.254.169.254.",
    "http://0251.0376.0251.0376",
    "http://[::ffff:169.254.169.254]",
    "http://[64:ff9b::a9fe:a9fe]",
    "http://169.254.170.2",
    "http://[fd00:ec2::254]",
    "http://100.100.100.200",
    "http://192.0.0.192",
    // A path no metadata service answers, so that even a regression (on a
    // cloud CI runner) would not request anything real.
  ].map((origin) => `${origin}/nextrs-permission-test`);
  const out = {
    allowed: await later(() => rawFetch(`http://${http}/ok`)),
    otherPort: await later(() => rawFetch(`http://${other}/ok`)),
    fileScheme: await later(() => rawFetch("file:///etc/passwd")),
    ftpScheme: await later(() => rawFetch(`ftp://${http}/`)),
    dataScheme: await later(() => rawFetch("data:text/plain,x")),
    credentials: await later(() => rawFetch(`http://user:pw@${http}/ok`)),
    internalFlag: await later(() => rawFetch(`http://${other}/ok`, { internal: true })),
    hostHeader: await later(() => rawFetch(`http://${http}/ok`, { headers: [["host", other]] })),
    redirectAllowed: await later(() =>
      rawFetch(`http://${http}/redirect?to=${encodeURIComponent(`http://${http}/ok`)}`, { redirect: "follow" }),
    ),
    redirectOtherPort: await later(() =>
      rawFetch(`http://${http}/redirect?to=${encodeURIComponent(`http://${other}/ok`)}`, { redirect: "follow" }),
    ),
    redirectMetadata: await later(() =>
      rawFetch(`http://${http}/redirect?to=${encodeURIComponent("http://169.254.169.254/nextrs-permission-test")}`, {
        redirect: "follow",
      }),
    ),
    redirectFile: await later(() =>
      rawFetch(`http://${http}/redirect?to=${encodeURIComponent("file:///etc/passwd")}`, { redirect: "follow" }),
    ),
    apiAllowed: await later(async () => (await fetch(`http://${http}/ok`)).status),
    apiOtherPort: await later(async () => (await fetch(`http://${other}/ok`)).status),
    metadata: {},
  };
  for (const url of metadata) out.metadata[url] = await later(() => rawFetch(url));
  return out;
}

async function socketCases(req) {
  const tcp = Number(req.headers["x-tcp"]);
  const other = Number(req.headers["x-tcp-denied"]);
  const tlsOther = Number(req.headers["x-tcp-tls-other"]);
  const connect = async (host, port) => {
    const id = ops.op_nextrs_socket_open();
    try {
      await ops.op_nextrs_socket_connect(id, { host, port });
      return "connected";
    } finally {
      ops.op_nextrs_socket_close(id, false);
    }
  };
  const upgrade = async (port, insecure) => {
    const id = ops.op_nextrs_socket_open();
    try {
      await ops.op_nextrs_socket_connect(id, { host: "127.0.0.1", port });
      await ops.op_nextrs_socket_upgrade_tls(id, { serverName: "localhost", context: null, insecure });
      return "handshake";
    } finally {
      ops.op_nextrs_socket_close(id, false);
    }
  };
  return {
    allowed: await later(() => connect("127.0.0.1", tcp)),
    otherPort: await later(() => connect("127.0.0.1", other)),
    metadata: await later(() => connect("169.254.169.254", 80)),
    metadataV6: await later(() => connect("fd00:ec2::254", 80)),
    metadataMapped: await later(() => connect("::ffff:169.254.169.254", 80)),
    metadataNat64: await later(() => connect("64:ff9b::a9fe:a9fe", 80)),
    unlistedName: await later(() => connect("g9-unlisted.invalid", tcp)),
    lookupListed: await later(async () =>
      (await ops.op_nextrs_dns_lookup("localhost", 4)).map((answer) => answer.address),
    ),
    lookupUnlisted: await later(() => ops.op_nextrs_dns_lookup("g9-unlisted.invalid", 0)),
    apiLookupUnlisted: await later(
      () =>
        new Promise((resolve, reject) =>
          require("node:dns").lookup("g9-unlisted.invalid", (error, address) =>
            error ? reject(error) : resolve(address),
          ),
        ),
    ),
    tlsInsecure: await later(() => upgrade(tcp, true)),
    tlsInsecureOther: await later(() => upgrade(tlsOther, true)),
    insecureAllowedCheck: ops.op_nextrs_tls_insecure_allowed("127.0.0.1", tcp),
    emptyAlpn: await later(async () => {
      const id = ops.op_nextrs_socket_open();
      try {
        await ops.op_nextrs_socket_connect(id, { host: "127.0.0.1", port: tcp });
        await ops.op_nextrs_socket_upgrade_tls(id, {
          serverName: "localhost",
          context: null,
          options: { alpn: [""] },
        });
        return "handshake";
      } finally {
        ops.op_nextrs_socket_close(id, false);
      }
    }),
  };
}

async function unavailableCases() {
  return {
    fetch: await later(() => rawFetch("http://127.0.0.1:9/")),
    socketOpen: sync(() => ops.op_nextrs_socket_open()),
    lookup: await later(() => ops.op_nextrs_dns_lookup("localhost", 0)),
  };
}

async function processCases() {
  const cp = require("node:child_process");
  return {
    spawn: sync(() => cp.spawn("sh", ["-c", "true"])),
    execSync: sync(() => cp.execSync("true")),
    worker: sync(() => new (require("node:worker_threads").Worker)("x")),
    dlopen: typeof process.dlopen,
    binding: sync(() => process.binding("fs")),
    linkedBinding: typeof process._linkedBinding,
    requireAddon: sync(() => require("./addon.node")),
    importAddon: await later(() => import(`${dist}/addon.node`)),
    importWasm: await later(() => import(`${dist}/module.wasm`)),
    requireModule: sync(() => require("./inside-module.js").value),
    rawResolveModule: sync(() => ops.op_nextrs_resolve_require("./inside-module.js", __filename, [dist], [".js"], false)),
    rawResolveOutside: sync(() => ops.op_nextrs_resolve_require("../secret.txt", __filename, [dist], [".js", ".txt"], false)),
    processExit: sync(() => process.exit(1)),
    processKill: sync(() => process.kill(process.pid)),
    processAbort: sync(() => process.abort()),
  };
}

async function internalCases() {
  return {
    bootstrap: typeof globalThis.__bootstrap,
    deno: typeof globalThis.Deno,
    internal: typeof globalThis.__nextrsInternal,
    opPanic: sync(() => ops.op_panic("permission test")),
    lazyScriptUnknown: sync(() => ops.op_nextrs_lazy_script_source("../../etc/passwd")),
    importExtCore: await later(() => import("ext:core/mod.js")),
    importExtWeb: await later(() => import("ext:deno_web/00_infra.js")),
    importData: await later(() => import("data:text/javascript,export default 1")),
    lazyBuiltins: [
      typeof require("node:net").Socket,
      typeof require("node:tls").connect,
      typeof require("node:dns").lookup,
    ],
  };
}

async function privateCases(req) {
  const http = Number(req.headers["x-http-port"]);
  const tcp = Number(req.headers["x-tcp"]);
  return {
    fetchLocalhost: await later(() => rawFetch(`http://localhost:${http}/ok`)),
    fetchLoopbackLiteral: await later(() => rawFetch(`http://127.0.0.1:${http}/ok`)),
    connectLocalhost: await later(async () => {
      const id = ops.op_nextrs_socket_open();
      try {
        await ops.op_nextrs_socket_connect(id, { host: "localhost", port: tcp });
        return "connected";
      } finally {
        ops.op_nextrs_socket_close(id, false);
      }
    }),
    lookupLocalhost: await later(() => ops.op_nextrs_dns_lookup("localhost", 0)),
  };
}

async function hookCases() {
  return { rawOps: typeof globalThis.__nextrsTestRawOps, bootstrap: typeof globalThis.__bootstrap };
}

const CASES = {
  private: privateCases,
  hook: hookCases,
  fs: fsCases,
  env: envCases,
  fetch: fetchCases,
  sockets: socketCases,
  unavailable: unavailableCases,
  process: processCases,
  internals: internalCases,
};

exports.handler = async (req, res) => {
  const name = new URL(req.url, "http://localhost").searchParams.get("case");
  let out;
  try {
    out = await CASES[name](req);
  } catch (error) {
    out = { harnessError: report(error) };
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
