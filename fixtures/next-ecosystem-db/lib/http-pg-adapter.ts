// A minimal Prisma 7 driver adapter that sends SQL over HTTP (fetch) to a
// SQL-over-HTTP endpoint (started by tests/compat/ecosystem-db.mjs), in the
// shape of fetch-based adapters for serverless Postgres services. The
// application opens no socket: Prisma's client runtime and WASM query
// compiler run, and every query is a fetch. Database errors arrive as HTTP
// 500 with { message, code } and are thrown as plain errors carrying the
// SQLSTATE code.
const OID: Record<number, number> = { 16: 5, 20: 1, 21: 0, 23: 0, 25: 7, 1043: 7, 700: 2, 701: 3, 1700: 4, 1114: 10, 1184: 10, 1082: 8, 114: 11, 3802: 11, 2950: 15 };

async function call(base: string, path: string, body: unknown) {
  const r = await fetch(base + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  const j = await r.json();
  if (!r.ok) throw Object.assign(new Error(j.message), { code: j.code });
  return j;
}

class Queryable {
  provider = "postgres" as const;
  adapterName = "ecodb-http-pg";
  constructor(protected base: string, protected tx?: string) {}
  async queryRaw(q: { sql: string; args: unknown[] }) {
    const r = await call(this.base, "/query", { sql: q.sql, args: q.args, tx: this.tx });
    const columnTypes = r.fields.map((f: { oid: number }) => OID[f.oid] ?? 7);
    // JSON columns travel as text, as the database sends them.
    const rows = r.rows.map((row: unknown[]) => row.map((v, i) => (columnTypes[i] === 11 && v !== null && typeof v === "object" ? JSON.stringify(v) : v)));
    return { columnNames: r.fields.map((f: { name: string }) => f.name), columnTypes, rows };
  }
  async executeRaw(q: { sql: string; args: unknown[] }) {
    return (await call(this.base, "/query", { sql: q.sql, args: q.args, tx: this.tx })).rowCount ?? 0;
  }
}
class Tx extends Queryable {
  options = { usePhantomQuery: false };
  async commit() { await call(this.base, "/commit", { tx: this.tx }); }
  async rollback() { await call(this.base, "/rollback", { tx: this.tx }); }
  async createSavepoint(n: string) { await this.executeRaw({ sql: `SAVEPOINT ${n}`, args: [] }); }
  async rollbackToSavepoint(n: string) { await this.executeRaw({ sql: `ROLLBACK TO SAVEPOINT ${n}`, args: [] }); }
  async releaseSavepoint(n: string) { await this.executeRaw({ sql: `RELEASE SAVEPOINT ${n}`, args: [] }); }
}
class Adapter extends Queryable {
  async startTransaction(isolationLevel?: string) {
    const { tx } = await call(this.base, "/begin", { isolationLevel });
    return new Tx(this.base, tx);
  }
  async executeScript(script: string) {
    for (const s of script.split(";").map((x) => x.trim()).filter(Boolean)) await this.executeRaw({ sql: s, args: [] });
  }
  getConnectionInfo() { return { supportsRelationJoins: true }; }
  async dispose() {}
}
export class HttpPgAdapterFactory {
  provider = "postgres" as const;
  adapterName = "ecodb-http-pg";
  constructor(private base: string) {}
  async connect() { return new Adapter(this.base); }
}
