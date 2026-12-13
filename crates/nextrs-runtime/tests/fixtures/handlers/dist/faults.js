// Ways for JavaScript to take its isolate down, or to hang (x-mode).
// Also reports this isolate's identity, so tests can tell isolates and
// generations apart: x-mode "whoami".
globalThis.__isolateId ??= Math.random().toString(36).slice(2);
globalThis.__served ??= 0;

exports.handler = async (req, res) => {
  const mode = req.headers["x-mode"];
  globalThis.__served++;
  switch (mode) {
    case "whoami": {
      const delay = Number(req.headers["x-delay"] ?? 0);
      if (delay) await new Promise((resolve) => setTimeout(resolve, delay));
      return res.end(`${globalThis.__isolateId}:${globalThis.__served}`);
    }
    // Node exits on these when nothing listens; so does the isolate.
    case "uncaught":
      setTimeout(() => {
        throw new Error("uncaught from a timer");
      }, 1);
      return res.end("scheduled");
    case "rejection":
      Promise.reject(new Error("unhandled rejection"));
      return res.end("scheduled");
    // Busy on the CPU for x-delay ms, then answers (below the watchdog).
    case "spin": {
      const until = Date.now() + Number(req.headers["x-delay"] ?? 200);
      while (Date.now() < until) {}
      return res.end(`${globalThis.__isolateId}:spun`);
    }
    // Blocks the thread without using the CPU for x-delay ms (as a
    // synchronous read on a stalled disk does): not a runaway.
    case "block": {
      const ms = Number(req.headers["x-delay"] ?? 1500);
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
      return res.end(`${globalThis.__isolateId}:blocked`);
    }
    // Busy for x-delay ms in all, in 2 ms slices that each yield to the
    // event loop (a timer): many short turns, never one long one (RE-5F).
    case "yielding": {
      const until = Date.now() + Number(req.headers["x-delay"] ?? 2000);
      let slices = 0;
      while (Date.now() < until) {
        const slice = Date.now() + 2;
        while (Date.now() < slice) {}
        slices++;
        await new Promise((resolve) => setTimeout(resolve, 1));
      }
      return res.end(`${globalThis.__isolateId}:yielded:${slices}`);
    }
    // CPU-bound: only the stall watchdog stops these.
    case "loop":
      for (;;) {}
    case "microtask-loop":
      for (;;) await null;
    case "oom": {
      const hoard = [];
      for (;;) hoard.push(new Array(100000).fill(Math.random()));
    }
    // Reaches the heap limit with one allocation much larger than the
    // pages around it: 24 MiB arrays, each a single large object.
    case "oom-large": {
      const hoard = [];
      for (;;) hoard.push(new Array(3 * 1024 * 1024).fill(Math.random()));
    }
    // Never settles; only the request deadline ends it.
    case "never":
      return new Promise(() => {});
    case "never-after-head":
      res.writeHead(200, { "content-type": "text/plain" });
      res.write("started");
      return new Promise(() => {});
    // The isolate's id first (the write reaches Rust at once, even while
    // JavaScript then spins or waits), so a test can tell which requests
    // shared an isolate whatever dispatch decided.
    case "slow-tagged": {
      res.writeHead(200, { "content-type": "text/plain" });
      res.write(`${globalThis.__isolateId};`);
      await new Promise((resolve) => setTimeout(resolve, Number(req.headers["x-delay"] ?? 200)));
      return res.end("slow done");
    }
    case "loop-tagged":
      res.writeHead(200, { "content-type": "text/plain" });
      res.write(`${globalThis.__isolateId};`);
      for (;;) {}
    case "slow": {
      await new Promise((resolve) => setTimeout(resolve, Number(req.headers["x-delay"] ?? 200)));
      return res.end("slow done");
    }
    case "panic":
      globalThis.__nextrsFault("panic");
      return new Promise(() => {});
    // Blocks the isolate thread in Rust for x-delay ms (fault-injection
    // builds): termination cannot interrupt it.
    case "block-native":
      res.writeHead(200, { "content-type": "text/plain" });
      res.write(`${globalThis.__isolateId};`);
      globalThis.__nextrsFault(`block-native:${Number(req.headers["x-delay"] ?? 2000)}`);
      return res.end("unblocked");
    case "drop-responses":
      res.write("before");
      await new Promise((resolve) => setTimeout(resolve, 5));
      globalThis.__nextrsFault("drop-responses");
      return new Promise(() => {});
    default:
      return res.end("ok");
  }
};
