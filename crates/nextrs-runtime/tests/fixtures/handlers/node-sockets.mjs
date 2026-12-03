// Runs the node:net fixture (dist/sockets.js) under Node.js against the same
// kinds of servers tests/sockets.rs starts, so NextRS's results can be
// compared with Node's for the same code. Development tool, not a test:
//
//   node crates/nextrs-runtime/tests/fixtures/handlers/node-sockets.mjs [case ...]
//
// Prints one JSON line per case: { case, node: <result> }.
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);
const fixture = require(join(here, "dist", "sockets.js"));

function listen(onConnection) {
  return new Promise((resolve) => {
    const server = createServer(onConnection);
    server.listen(0, "127.0.0.1", () => resolve(server));
  });
}

const servers = {
  echo: await listen((socket) => {
    socket.on("data", (chunk) => socket.write(chunk));
    socket.on("end", () => socket.end());
    socket.on("error", () => {});
  }),
  flood: await listen((socket) => {
    const chunk = Buffer.alloc(64 * 1024, 0x41);
    const pump = () => {
      while (socket.writable && socket.write(chunk));
    };
    socket.on("drain", pump);
    socket.on("error", () => {});
    pump();
  }),
  silent: await listen((socket) => {
    socket.resume();
    socket.on("error", () => {});
  }),
  greet: await listen((socket) => {
    socket.end("hello");
    socket.on("error", () => {});
  }),
  reset: await listen((socket) => {
    socket.once("data", () => socket.resetAndDestroy());
    socket.on("error", () => {});
  }),
  denied: await listen((socket) => socket.resume()),
  httpOnly: await listen((socket) => socket.resume()),
};
// A closed port: bind, then close.
const closedPort = await new Promise((resolve) => {
  const server = createServer();
  server.listen(0, "127.0.0.1", () => {
    const { port } = server.address();
    server.close(() => resolve(port));
  });
});

const addr = (server) => `127.0.0.1:${server.address().port}`;
const headers = {
  "x-echo": addr(servers.echo),
  "x-flood": addr(servers.flood),
  "x-silent": addr(servers.silent),
  "x-greet": addr(servers.greet),
  "x-reset": addr(servers.reset),
  "x-denied": addr(servers.denied),
  "x-http-only": addr(servers.httpOnly),
  "x-closed": `127.0.0.1:${closedPort}`,
};

async function run(name) {
  let body = "";
  const res = {
    setHeader() {},
    end(text) {
      body = text;
    },
  };
  await fixture.handler({ url: `/sockets?case=${name}`, headers }, res);
  return JSON.parse(body);
}

const wanted = process.argv.slice(2);
const names = wanted.length ? wanted : ["echo", "writeBeforeConnect", "greet", "halfOpen", "refused", "limit", "timeout", "pauseResume", "cork", "large", "destroyWhileConnecting", "reconnect", "options", "badArgs", "context", "reset", "abort"];
for (const name of names) {
  const result = await run(name);
  console.log(JSON.stringify({ case: name, node: result }));
}
for (const server of Object.values(servers)) server.close();
process.exit(0);
