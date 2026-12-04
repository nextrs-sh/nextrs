import { randomUUID } from "node:crypto";

// One id per JavaScript realm: per process in next start, per isolate in
// NextRS (module state is per isolate).
const ID = Symbol.for("nextrs-fixture.isolate");
export function isolateId(): string {
  const g = globalThis as Record<symbol, string | undefined>;
  return (g[ID] ??= randomUUID().slice(0, 8));
}
