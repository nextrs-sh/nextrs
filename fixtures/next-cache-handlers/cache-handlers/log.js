// A call log shared by the handlers of one process (isolate).
const LOG = Symbol.for("nextrs-fixture.cache-log");
globalThis[LOG] ??= [];
module.exports = function record(handler, method, detail) {
  globalThis[LOG].push({ handler, method, ...detail });
};
