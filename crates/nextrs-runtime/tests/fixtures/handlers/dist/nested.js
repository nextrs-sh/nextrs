// Nested-request tests (RE-5 prerequisite): a parent fetches a child from
// its own server with Next's internal marker, as a redirecting Server
// Action does. /parent?children=N fetches /child N times at once and
// answers their bodies; /recurse?depth=N fetches /recurse?depth=N-1 until
// 0. x-delay delays the child (ms). /report answers the most parents and
// children that ran at once.
globalThis.__nested ??= { parents: 0, children: 0, maxParents: 0, maxChildren: 0 };

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

exports.handler = async (req, res) => {
  const state = globalThis.__nested;
  const url = new URL(req.url, "http://localhost");
  // /upload?fail=0|1: an internal POST whose streamed body ends after two
  // chunks, or whose source fails after the first (a client gone
  // mid-upload while Next forwards its Server Action). The test's dispatch
  // records what arrived.
  if (url.pathname === "/upload") {
    const fail = url.searchParams.get("fail") === "1";
    let sent = false;
    const body = new ReadableStream({
      async pull(controller) {
        if (!sent) {
          sent = true;
          controller.enqueue(new TextEncoder().encode("hello "));
          return;
        }
        await sleep(50);
        if (fail) {
          controller.error(new Error("source failed"));
        } else {
          controller.enqueue(new TextEncoder().encode("world"));
          controller.close();
        }
      },
    });
    let outcome;
    try {
      const reply = await fetch("http://localhost/sink", { method: "POST", body, duplex: "half", next: { internal: 1 } });
      outcome = `status=${reply.status}`;
      await reply.text();
    } catch (error) {
      outcome = `error=${error.name}`;
    }
    res.end(outcome);
    return;
  }
  if (url.pathname === "/report") {
    res.end(JSON.stringify({ maxParents: state.maxParents, maxChildren: state.maxChildren }));
    return;
  }
  if (url.pathname === "/child") {
    state.children++;
    state.maxChildren = Math.max(state.maxChildren, state.children);
    try {
      // x-busy: hold the isolate's CPU this many ms first (under the
      // watchdog's stall timeout): a cancellation is not processed then.
      const busy = Number(req.headers["x-busy"] ?? 0);
      for (const end = Date.now() + busy; Date.now() < end; );
      await sleep(Number(req.headers["x-delay"] ?? 0));
      // x-spin: stall the isolate (the CPU watchdog replaces it).
      if (req.headers["x-spin"]) {
        for (;;) {}
      }
      res.end("child");
    } finally {
      state.children--;
    }
    return;
  }
  // /own-origin?origin=URL fetches URL + "/child" with Next's internal
  // marker, as a redirecting Server Action fetches
  // process.env.__NEXT_PRIVATE_ORIGIN.
  if (url.pathname === "/own-origin") {
    try {
      const reply = await fetch(`${url.searchParams.get("origin")}/child`, { next: { internal: 1 } });
      res.end(`${reply.status}:${await reply.text()}`);
    } catch (error) {
      res.statusCode = 502;
      res.end(`failed:${error.cause?.code ?? error.code ?? error.message}`);
    }
    return;
  }
  if (url.pathname === "/recurse") {
    const depth = Number(url.searchParams.get("depth"));
    if (depth <= 0) {
      res.end("bottom");
      return;
    }
    try {
      const reply = await fetch(`http://localhost/recurse?depth=${depth - 1}`, {
        next: { internal: 1 },
      });
      res.statusCode = reply.status;
      res.end(`${depth}>${await reply.text()}`);
    } catch (error) {
      res.statusCode = 502;
      res.end(`${depth}!${error.message}`);
    }
    return;
  }
  // RE-5.1B: /abandon?children=N&after=MS starts N children and aborts
  // their fetches after MS, then answers; the children keep running.
  // /settled?children=N answers how many children were fetched and how
  // many fetches failed (beyond MAX_INTERNAL_REQUESTS they fail at once).
  if (url.pathname === "/abandon" || url.pathname === "/settled") {
    const children = Number(url.searchParams.get("children") ?? 1);
    const headers = {};
    for (const name of ["x-delay", "x-spin", "x-busy"]) {
      if (req.headers[name]) headers[name] = req.headers[name];
    }
    const controller = new AbortController();
    const fetches = Array.from({ length: children }, () =>
      fetch("http://localhost/child", {
        next: { internal: 1 },
        headers,
        signal: url.pathname === "/abandon" ? controller.signal : undefined,
      }).then((r) => r.text()),
    );
    if (url.pathname === "/abandon") {
      await sleep(Number(url.searchParams.get("after") ?? 50));
      controller.abort();
    }
    const results = await Promise.allSettled(fetches);
    const ok = results.filter((r) => r.status === "fulfilled").length;
    res.end(`${url.pathname.slice(1)}:ok=${ok},failed=${children - ok}`);
    return;
  }
  // A parent.
  state.parents++;
  state.maxParents = Math.max(state.maxParents, state.parents);
  try {
    const children = Number(url.searchParams.get("children") ?? 1);
    const delay = req.headers["x-delay"] ?? "0";
    const replies = await Promise.all(
      Array.from({ length: children }, () =>
        fetch("http://localhost/child", { next: { internal: 1 }, headers: { "x-delay": delay } }),
      ),
    );
    const bodies = await Promise.all(replies.map((r) => r.text()));
    res.end(replies.map((r, i) => `${r.status}:${bodies[i]}`).join(","));
  } finally {
    state.parents--;
  }
};
