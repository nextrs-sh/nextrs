// A bootstrap that succeeds until the file NEXTRS_TEST_BOOT_FAIL_MARKER (a
// path inside dist/, the isolate's read root) exists, and throws once it
// does. The test creates the file after the first isolate has served a
// request, so every later replacement fails its bootstrap. No clock is
// involved.
if (require("node:fs").existsSync(process.env.NEXTRS_TEST_BOOT_FAIL_MARKER)) {
  throw new Error("bootstrap switched off");
}
