// node:vm contexts beyond a single promise: errors crossing back,
// callbacks into the main context, dynamic import() reached indirectly,
// promises outliving their context, and many short-lived contexts. None may
// crash the process or reach a module loader; the isolate keeps serving.
const vm = require("node:vm");

const unhandled = [];
process.on("unhandledRejection", (reason) => unhandled.push(String(reason?.message ?? reason)));

const tick = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (promise) =>
  Promise.resolve(promise).then(
    (value) => ({ value: String(value) }),
    (error) => ({ error: String(error?.code ?? error?.name ?? error) }),
  );

exports.handler = async (req, res) => {
  const mode = req.headers["x-mode"];
  // Leaves rejections and timers scheduled inside vm contexts behind and
  // answers at once: the isolate may be torn down while they are pending.
  if (mode === "pending") {
    for (let i = 0; i < 50; i++) {
      vm.runInNewContext("new Promise((_, reject) => later(() => reject(new Error('after'))))", {
        later: (fn) => setTimeout(fn, 200),
      });
      vm.runInNewContext("new Promise(() => {})", {});
    }
    res.end("pending");
    return;
  }

  // Busy inside a vm script: the stall watchdog terminates the isolate
  // while the vm op is running the script (on the stack).
  if (mode === "spin-in-vm") {
    vm.runInNewContext("for (;;) {}", {});
    res.end("unreachable");
    return;
  }
  // Allocates inside a vm context until the heap limit replaces the
  // isolate, with other contexts still holding pending work.
  if (mode === "oom-in-vm") {
    vm.runInNewContext("const keep = []; for (;;) keep.push(new Array(1e5).fill(1));", {});
    res.end("unreachable");
    return;
  }

  unhandled.length = 0;
  const out = {};

  // A synchronous throw crosses back as the context's own error object:
  // its name and message survive, its class is the context's (as in Node).
  try {
    vm.runInNewContext("null.x", {});
  } catch (error) {
    out.syncName = error.name;
    out.syncOuterInstance = error instanceof TypeError;
  }
  try {
    vm.runInNewContext("throw 'plain'", {});
  } catch (error) {
    out.syncValue = error;
  }
  // A syntax error in the script.
  try {
    vm.runInNewContext("let let = 1", {});
  } catch (error) {
    out.syntaxName = error.name;
  }

  // Callbacks from the context into the main context, async and sync.
  out.callback = await vm.runInNewContext("new Promise((resolve) => later(() => resolve(add(2, 3))))", {
    later: (fn) => setTimeout(fn, 5),
    add: (a, b) => a + b,
  });

  // import() reached through eval and new Function inside the context:
  // refused, never loaded.
  out.evalImport = await settle(vm.runInNewContext("eval(\"import('node:fs')\")", {}));
  out.functionImport = await settle(vm.runInNewContext("new Function(\"return import('node:fs')\")()", {}));
  out.dataImport = await settle(vm.runInNewContext("eval(\"import('data:text/javascript,export default 1')\")", {}));

  // A promise whose context nothing references any more, rejected after a
  // macrotask: handled in the main context.
  let orphan = vm.runInNewContext("new Promise((_, reject) => later(() => reject(new Error('orphan'))))", {
    later: (fn) => setTimeout(fn, 10),
  });
  const orphanResult = orphan.then(String, (error) => error.message);
  orphan = null;
  await tick(20);
  out.orphan = await orphanResult;

  // Sandboxes whose accessors throw: copying them in (a getter, a Proxy
  // trap) or back (a setter) reports the exception to the caller.
  const thrown = (fn) => {
    try {
      fn();
      return "no error";
    } catch (error) {
      return String(error?.message ?? error);
    }
  };
  out.getterThrows = thrown(() =>
    vm.runInNewContext("1", Object.defineProperty({}, "x", { enumerable: true, get() { throw new Error("getter"); } })),
  );
  out.trapThrows = thrown(() =>
    vm.runInNewContext("1", new Proxy({}, { ownKeys() { throw new Error("ownKeys"); } })),
  );
  out.setterThrows = thrown(() =>
    vm.runInNewContext(
      "y = 2",
      Object.defineProperty({}, "y", { enumerable: true, get() { return 1; }, set() { throw new Error("setter"); } }),
    ),
  );
  // A stack trace formatted for an error thrown inside a context.
  try {
    vm.runInNewContext("function inner() { throw new Error('traced') } inner()", {}, { filename: "traced-script.js" });
  } catch (error) {
    out.stackHasScript = String(error.stack).includes("traced-script.js") && String(error.stack).includes("inner");
  }

  // Many short-lived contexts with settled and rejected promises.
  let sum = 0;
  for (let i = 0; i < 200; i++) {
    sum += await vm.runInNewContext("Promise.resolve(n)", { n: 1 });
    await vm.runInNewContext("Promise.reject(new Error('r'))", {}).catch(() => 0);
  }
  out.many = sum;

  await tick(20);
  out.unhandled = [...unhandled];
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
