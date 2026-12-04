// Redis key names for the ES module handlers: a cache key can be long (it
// holds the function's arguments), so it is hashed.
import { createHash } from "node:crypto";

export const entryKey = (prefix, kind, cacheKey) => `${prefix}:${kind}:${createHash("sha256").update(cacheKey).digest("base64url")}`;
