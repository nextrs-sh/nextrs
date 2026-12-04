// Prints Next.js's own answers for the env file corpus in
// crates/nextrs-cli/tests/fixtures/env-files/cases.json, as
// crates/nextrs-cli/tests/fixtures/env-files/expected.json. The tests of
// `nextrs start --load-env` (crates/nextrs-cli/src/env_files/tests.rs) load
// the same cases and compare. Run with the Node.js version NextRS reports
// (22.20.0) and the @next/env of the pinned Next.js:
//
//   node scripts/env-files-corpus.mjs fixtures/next-app/node_modules/@next/env \
//     > crates/nextrs-cli/tests/fixtures/env-files/expected.json
//
// Each case runs in its own process whose environment is exactly the case's
// explicit variables (NODE_ENV=production unless the case sets it), as
// `next start` would see them, and calls `loadEnvConfig(dir, false)` (the
// production mode `next start` uses). Recorded: the whole `process.env`
// afterwards and the files it failed to load.
import { execFileSync } from "node:child_process";
import { mkdtempSync, writeFileSync, rmSync, readFileSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const envModule = resolve(process.argv[2] ?? join(here, "../fixtures/next-app/node_modules/@next/env"));
const { version } = JSON.parse(readFileSync(join(envModule, "package.json"), "utf8"));
const corpus = JSON.parse(
  readFileSync(join(here, "../crates/nextrs-cli/tests/fixtures/env-files/cases.json"), "utf8"),
);

const child = `
const { loadEnvConfig } = require(process.argv[1]);
const failed = [];
loadEnvConfig(process.argv[2], false, {
  info() {},
  error(message) { failed.push(String(message)); },
});
const env = {};
for (const key of Object.keys(process.env).sort()) env[key] = process.env[key];
process.stdout.write(JSON.stringify({ env, failed }));
`;

const results = {};
for (const testCase of corpus.cases) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "nextrs-env-corpus-")));
  try {
    for (const [name, contents] of Object.entries(testCase.files)) {
      writeFileSync(join(dir, name), contents);
    }
    const env = { NODE_ENV: "production", ...(testCase.explicit ?? {}) };
    const out = JSON.parse(execFileSync(process.execPath, ["-e", child, envModule, dir], { env }));
    // "Failed to load env from <dir>/<file>": the file name only.
    out.failed = out.failed.map((message) => basename(message.replace(/^Failed to load env from /, "")));
    results[testCase.name] = out;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
process.stdout.write(
  JSON.stringify({ node: process.version, nextEnv: version, cases: results }, null, 2) + "\n",
);
