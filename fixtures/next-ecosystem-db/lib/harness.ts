// Shared scenario harness. Every route answers one scenario of one package
// with JSON: { pkg, scenario, iso, ok, result } or { ..., ok: false, error }.
// A scenario that is meant to fail catches the error itself and returns it
// inside `result` (serialized by `serr`), so `ok: false` always means the
// scenario did not behave as written. Results hold no timings, process ids
// or backend ids: only values both servers should agree on.

export type Ctx = {
  /** Unique per request from the runner: rows a scenario writes use it. */
  key: string;
  /** application_name / appName / program_name for this scenario's connections. */
  app: string;
  params: URLSearchParams;
};

export function env(name: string): string {
  const v = process.env[name];
  if (!v) throw new Error(`missing environment variable ${name}`);
  return v;
}

export const cfg = {
  get pgUrl() { return env("ECODB_PG_URL"); },
  get mysqlUrl() { return env("ECODB_MYSQL_URL"); },
  get mongoUrl() { return env("ECODB_MONGO_URL"); },
  get ca() { return env("ECODB_CA_PEM"); },
  get wrongCa() { return env("ECODB_WRONG_CA_PEM"); },
  /** host:port of a TCP server that accepts connections and never answers. */
  get hang() { return env("ECODB_HANG_ADDR"); },
  /** host:port where nothing listens. */
  get closed() { return env("ECODB_CLOSED_ADDR"); },
  get sqlHttp() { return env("ECODB_SQL_HTTP_URL"); },
};

/** The same URL with another host:port (or password). */
export function withAddr(url: string, addr: string): string {
  const u = new URL(url);
  u.host = addr;
  return u.toString();
}
export function withPassword(url: string, password: string): string {
  const u = new URL(url);
  u.password = password;
  return u.toString();
}

/** One identifier per isolate (NextRS) or process (next start). */
export function iso(): string {
  const g = globalThis as { __ecodbIso?: string };
  g.__ecodbIso ??= Math.random().toString(36).slice(2, 8);
  return g.__ecodbIso;
}

/**
 * A client kept for the life of the isolate (or process), as applications
 * keep their pools in module scope. Stored on globalThis so every route
 * bundle of the build shares it.
 */
export function shared<T>(name: string, create: () => T): T {
  const g = globalThis as { __ecodbShared?: Map<string, unknown> };
  g.__ecodbShared ??= new Map();
  if (!g.__ecodbShared.has(name)) g.__ecodbShared.set(name, create());
  return g.__ecodbShared.get(name) as T;
}
export function hasShared(name: string): boolean {
  return !!(globalThis as { __ecodbShared?: Map<string, unknown> }).__ecodbShared?.has(name);
}
export function dropShared(name: string): void {
  (globalThis as { __ecodbShared?: Map<string, unknown> }).__ecodbShared?.delete(name);
}

export const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Error to plain JSON: the fields drivers put their codes in. */
export function serr(e: unknown, depth = 0): Record<string, unknown> {
  if (!e || typeof e !== "object") return { name: typeof e, message: String(e) };
  const o = e as Record<string, unknown>;
  const out: Record<string, unknown> = {
    name: o.name ?? (o.constructor as { name?: string } | undefined)?.name,
    message: typeof o.message === "string" ? o.message : String(o.message),
  };
  for (const k of ["code", "errno", "sqlState", "severity", "codeName", "errorLabels", "kind", "fatal"]) {
    const v = o[k];
    if (v !== undefined && v !== null && typeof v !== "function") out[k] = v;
  }
  if (Array.isArray(o.errorLabelSet)) out.errorLabels = o.errorLabelSet;
  else if (o.errorLabelSet instanceof Set) out.errorLabels = [...o.errorLabelSet].sort();
  if (o.meta && typeof o.meta === "object" && depth < 2) out.meta = JSON.parse(JSON.stringify(o.meta));
  if (o.cause && depth < 3) out.cause = serr(o.cause, depth + 1);
  return out;
}

/** Runs `fn` and returns its error, or throws when it did not fail. */
export async function failure(fn: () => Promise<unknown>): Promise<Record<string, unknown>> {
  try {
    await fn();
  } catch (e) {
    return serr(e);
  }
  throw new Error("expected an error, the operation succeeded");
}

/** Resolves `fn` or reports that it was still pending after `ms`. */
export async function within<T>(ms: number, fn: Promise<T>): Promise<{ settled: true; value: T } | { settled: false }> {
  let t: ReturnType<typeof setTimeout> | undefined;
  const timer = new Promise<{ settled: false }>((r) => (t = setTimeout(() => r({ settled: false }), ms)));
  try {
    return await Promise.race([fn.then((value) => ({ settled: true as const, value })), timer]);
  } finally {
    clearTimeout(t);
  }
}

// Generous: connection setup on a loaded CI host can stall for seconds.
const SCENARIO_LIMIT_MS = 120_000;

export type Scenario = (ctx: Ctx) => Promise<unknown>;

export async function runScenario(pkg: string, scenarios: Record<string, Scenario>, req: Request, scenario: string): Promise<Response> {
  const url = new URL(req.url);
  const params = url.searchParams;
  const fn = scenarios[scenario];
  const body: Record<string, unknown> = { pkg, scenario, iso: iso() };
  if (!fn) return Response.json({ ...body, ok: false, error: { name: "UnknownScenario", message: scenario } }, { status: 404 });
  const ctx: Ctx = { key: params.get("key") ?? `${pkg}-${scenario}`, app: `ecodb.${pkg}.${scenario}.${iso()}`, params };
  let t: ReturnType<typeof setTimeout> | undefined;
  try {
    const result = await Promise.race([
      fn(ctx),
      new Promise((_, rej) => (t = setTimeout(() => rej(Object.assign(new Error(`scenario still running after ${SCENARIO_LIMIT_MS} ms`), { name: "ScenarioTimeout", code: "HANG" })), SCENARIO_LIMIT_MS))),
    ]);
    return Response.json({ ...body, ok: true, result: plain(result) });
  } catch (e) {
    return Response.json({ ...body, ok: false, error: serr(e) });
  } finally {
    clearTimeout(t);
  }
}

function plain(v: unknown): unknown {
  return JSON.parse(JSON.stringify(v ?? null, (_k, x) => (typeof x === "bigint" ? `${x}n` : x)));
}

/** Number of distinct values. */
export const distinct = (xs: unknown[]) => new Set(xs.map(String)).size;

/** Polls `check` every 50 ms until it is true (at most `ms`). */
export async function waitFor(check: () => Promise<boolean>, ms = 30_000): Promise<void> {
  const until = Date.now() + ms;
  while (!(await check())) {
    if (Date.now() > until) throw new Error(`condition not reached within ${ms} ms`);
    await sleep(50);
  }
}

/**
 * The warm path: a client kept in module scope (one per isolate or
 * process) answers a query. `reused` says whether an earlier request had
 * created it. With `?retry=1` (after a database restart) the query is
 * retried every 500 ms for up to 20 s; the first attempt's outcome is
 * returned beside the eventual result.
 */
export async function warm<C, R>(ctx: Ctx, name: string, create: () => C, query: (c: C) => Promise<R>) {
  const reused = hasShared(name);
  const client = shared(name, create);
  if (ctx.params.get("retry") !== "1") return { reused, rows: await query(client) };
  let firstAttempt: unknown = "ok";
  for (let attempt = 1; ; attempt++) {
    try {
      const rows = await query(client);
      return { reused, rows, firstAttempt, attempts: attempt };
    } catch (e) {
      if (attempt === 1) firstAttempt = serr(e);
      if (attempt >= 40) throw e;
      await sleep(500);
    }
  }
}
