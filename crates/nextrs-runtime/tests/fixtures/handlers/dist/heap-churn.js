// Short-lived allocations (tests/memory.rs): about 100 MB of small objects
// that die young, enough for young-generation collections at any
// semi-space size. They are kept in a batch so the compiler cannot remove
// them.
exports.handler = async (req, res) => {
  let batch = [];
  let made = 0;
  for (let i = 0; i < 1500000; i += 1) {
    batch.push({ i, s: [i] });
    if (batch.length === 1000) {
      made += batch.length;
      batch = [];
    }
  }
  res.end(String(made + batch.length));
};
