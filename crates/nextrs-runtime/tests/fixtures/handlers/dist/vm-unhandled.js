// A rejection left unhandled inside a vm context, in an isolate where
// nothing listens for unhandled rejections: as in Node without a
// listener, it ends the isolate, which is replaced; the error is
// formatted from the vm context first.
const vm = require("node:vm");

exports.handler = async (req, res) => {
  vm.runInNewContext("Promise.reject(new Error('unhandled in vm'))", {});
  res.end("scheduled");
};
