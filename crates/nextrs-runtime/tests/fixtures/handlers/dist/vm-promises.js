// Promises settled inside a vm context: a rejection (handled or not) or an
// async function that throws used to dereference a null pointer in
// deno_core's rejection callback and crash the process.
const vm = require("node:vm");

// Next's server registers an unhandledRejection listener; without one an
// unhandled rejection ends the isolate, as Node ends the process.
const unhandled = [];
process.on("unhandledRejection", (reason) => unhandled.push(String(reason?.message ?? reason)));

exports.handler = async (req, res) => {
  const out = {};
  out.resolved = await vm.runInNewContext("Promise.resolve(1)", {});
  out.awaited = await vm.runInNewContext("(async () => { await null; return 2 })()", {});
  out.caught = await vm.runInNewContext("Promise.reject(new Error('x')).catch(() => 3)", {});
  try {
    await vm.runInNewContext("Promise.reject(new Error('rejected'))", {});
  } catch (error) {
    out.rejected = error.message;
  }
  try {
    await vm.runInNewContext("(async () => { await null; throw new Error('thrown') })()", {});
  } catch (error) {
    out.thrown = error.message;
  }
  // Left unhandled inside the context: reported like one in the main
  // context, and the isolate keeps serving.
  vm.runInNewContext("Promise.reject(new Error('unhandled')); 0", {});
  await new Promise((resolve) => setTimeout(resolve, 20));
  out.unhandled = unhandled.includes("unhandled");
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
