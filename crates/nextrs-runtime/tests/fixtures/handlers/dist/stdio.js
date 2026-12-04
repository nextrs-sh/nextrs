// fs.write/writeSync and fs.fsync/fsyncSync on standard output and error.
// tests/stdio.rs runs it in a child process and reads the bytes that
// reached the child's stdout and stderr.
const fs = require("node:fs");

const attempt = (fn) => {
  try {
    return { value: fn() };
  } catch (e) {
    return { name: e.name, code: e.code, errno: e.errno, syscall: e.syscall, message: e.message };
  }
};
const callback = (start) =>
  new Promise((resolve) =>
    start((err, n, data) =>
      resolve({ code: err?.code ?? null, message: err?.message ?? null, n, data: Buffer.isBuffer(data) ? "buffer" : data }),
    ),
  );

exports.handler = async (req, res) => {
  const out = {};
  out.string = attempt(() => fs.writeSync(1, "STDIO-1 héllo\n"));
  // Bytes as given: not valid UTF-8, with a NUL.
  out.bytes = attempt(() => fs.writeSync(1, new Uint8Array([0x5b, 0xff, 0x00, 0xfe, 0x5d, 0x0a])));
  out.slice = attempt(() => fs.writeSync(2, Buffer.from("xxSTDIO-2 slice\nyy"), 2, 14));
  out.options = attempt(() => fs.writeSync(1, Buffer.from("..STDIO-1 options\n"), { offset: 2 }));
  out.hex = attempt(() => fs.writeSync(1, Buffer.from("STDIO-1 hex\n").toString("hex"), null, "hex"));
  out.ebadf = [0, 3, 1000].map((fd) => attempt(() => fs.writeSync(fd, "x")));
  out.fdType = attempt(() => fs.writeSync("1", "x"));
  out.fdRange = attempt(() => fs.writeSync(-1, "x"));
  out.data = attempt(() => fs.writeSync(1, 42));
  out.length = attempt(() => fs.writeSync(1, Buffer.from("abc"), 1, 5));
  out.positional = attempt(() => fs.writeSync(1, "x", 5));
  out.async = await callback((cb) => fs.write(1, "STDIO-1 async\n", cb));
  // sonic-boom's form: (fd, string, encoding, callback).
  out.asyncEncoding = await callback((cb) => fs.write(1, "STDIO-1 async utf8\n", "utf8", cb));
  out.asyncBuffer = await callback((cb) => fs.write(2, Buffer.from("STDIO-2 async\n"), cb));
  let sync = true;
  out.asyncIsAsync = await new Promise((resolve) => {
    fs.write(1, "STDIO-1 order\n", () => resolve(!sync));
    sync = false;
  });
  out.asyncEbadf = await callback((cb) => fs.write(5, "x", cb));
  out.noCallback = attempt(() => fs.write(1, "x"));
  // EINVAL when the child's streams are pipes, as Node reports; success
  // when they are files.
  out.fsync = attempt(() => fs.fsyncSync(1));
  out.fsyncAsync = await callback((cb) => fs.fsync(2, cb));
  out.fsyncEbadf = attempt(() => fs.fsyncSync(7));
  out.fsyncAsyncEbadf = await callback((cb) => fs.fsync(7, cb));
  let syncing = true;
  out.fsyncIsAsync = await new Promise((resolve) => {
    fs.fsync(1, () => resolve(!syncing));
    syncing = false;
  });
  res.end(JSON.stringify(out));
};
