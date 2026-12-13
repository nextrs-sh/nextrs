// JSON.parse of integer-like strings. Without V8's seeded array-index hash
// (v8_enable_seeded_array_index_hash), V8 hashes such strings by their
// value, so strings congruent modulo 2^16 share a string-table bucket and
// every internalization walks the whole chain: an attacker who posts them
// as JSON costs the isolate seconds. With a per-isolate random seed they
// cost what random strings cost.
exports.handler = (req, res) => {
  const STEP = 65536;
  const colliding = [];
  for (let n = 100000000 + 12345; n <= 999999999; n += STEP) colliding.push(String(n));
  let state = 0x9e3779b9;
  const next = () => {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return state >>> 0;
  };
  const random = colliding.map(() => String(100000000 + (next() % 900000000)));
  // About 900 KB each: the distinct strings, then repeats (each repeat is
  // another lookup in the string table).
  const body = (strings) => {
    const items = [];
    while (items.length < 82000) items.push(strings[items.length % strings.length]);
    return JSON.stringify(items);
  };
  const time = (text) => {
    const started = performance.now();
    const parsed = JSON.parse(text);
    if (parsed.length !== 82000) throw new Error("parse");
    return performance.now() - started;
  };
  const collidingText = body(colliding);
  const randomText = body(random);
  // Random first, each twice: the second measurement of each is reported.
  time(randomText);
  const randomMs = time(randomText);
  time(collidingText);
  const collidingMs = time(collidingText);
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify({ distinct: colliding.length, bytes: collidingText.length, randomMs, collidingMs }));
};
