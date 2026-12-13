// PBKDF2's per-call work limit (RC6-05): x-iterations, x-keylen and
// x-digest go to crypto.pbkdf2Sync (or x-api: "subtle" to deriveBits);
// answers the result's length, or the error's name, code and time.
const crypto = require("node:crypto");

exports.handler = async (req, res) => {
  const iterations = Number(req.headers["x-iterations"] ?? 1);
  const keylen = Number(req.headers["x-keylen"] ?? 32);
  const digest = req.headers["x-digest"] ?? "sha256";
  const started = Date.now();
  let out;
  try {
    if (req.headers["x-api"] === "subtle") {
      const key = await crypto.subtle.importKey("raw", new TextEncoder().encode("p"), "PBKDF2", false, ["deriveBits"]);
      const bits = await crypto.subtle.deriveBits({ name: "PBKDF2", hash: "SHA-256", salt: new Uint8Array(8), iterations }, key, keylen * 8);
      out = { ok: bits.byteLength };
    } else {
      out = { ok: crypto.pbkdf2Sync("p", "s", iterations, keylen, digest).length };
    }
  } catch (error) {
    out = { name: error.name, code: error.code ?? null, message: String(error.message) };
  }
  out.ms = Date.now() - started;
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
