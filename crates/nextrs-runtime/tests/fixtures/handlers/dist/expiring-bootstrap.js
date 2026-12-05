// A bootstrap that succeeds until NEXTRS_TEST_BOOT_UNTIL_MS (a Unix time in
// milliseconds) and throws after it: the first isolate starts, and every
// replacement started after that time fails its bootstrap.
if (Date.now() >= Number(process.env.NEXTRS_TEST_BOOT_UNTIL_MS)) {
  throw new Error("bootstrap expired");
}
