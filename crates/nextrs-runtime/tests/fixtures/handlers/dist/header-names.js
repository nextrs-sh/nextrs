// Request header names that are also Object.prototype property names. A
// client chooses them, so they must not break or corrupt the request
// objects. Reports what Node 24.18 reports for the same request (recorded
// by tests/executor.rs).
exports.handler = async (req, res) => {
  const h = req.headers;
  const d = req.headersDistinct;
  res.setHeader("content-type", "application/json");
  res.end(
    JSON.stringify({
      headersProto: Object.getPrototypeOf(h) === Object.prototype ? "Object.prototype" : "other",
      distinctProto: Object.getPrototypeOf(d) === null ? "null" : "other",
      ownKeys: Object.keys(h),
      distinctKeys: Object.keys(d),
      constructor: Object.hasOwn(h, "constructor") ? h.constructor : "(inherited)",
      proto: Object.hasOwn(h, "__proto__") ? h["__proto__"] : "(none)",
      hasownproperty: h.hasownproperty,
      distinctConstructor: d.constructor,
      distinctProto__: Object.hasOwn(d, "__proto__") ? d["__proto__"] : "(none)",
    }),
  );
};
