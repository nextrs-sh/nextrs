// The esm-escape build's "use cache" handler: it statically imports a
// module through cache-handlers/escape, a symbolic link that
// tests/compat/redis-cache-handlers.mjs points out of the project before
// the build. next start loads it; NextRS must refuse to start, because the
// link's target is outside the project.
import { marker } from "./escape/outside.mjs";

export default {
  marker,
  async get() {
    return undefined;
  },
  async set(_key, pending) {
    await new Response((await pending).value).arrayBuffer();
  },
  async refreshTags() {},
  async getExpiration() {
    return 0;
  },
  async updateTags() {},
};
