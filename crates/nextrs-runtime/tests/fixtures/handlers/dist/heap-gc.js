// A full GC at the end of a request, then nothing (tests/memory.rs, child
// process with --expose-gc): about 48 MiB of garbage is allocated, a turn
// boundary more than a second later lets the event loop sample the heap
// with the garbage in it, then gc() runs and the response ends.
// ?baseline: only the full GC, for the heap the isolate has without them.
exports.handler = async (req, res) => {
  if (new URL(req.url, "http://localhost").searchParams.has("baseline")) {
    globalThis.gc();
    res.end("0");
    return;
  }
  let garbage = [];
  for (let i = 0; i < 48; i += 1) garbage.push(new Array(131072).fill(i + 0.5));
  await new Promise((resolve) => setTimeout(resolve, 1200));
  const held = garbage.length;
  garbage = null;
  globalThis.gc();
  res.end(String(held));
};
