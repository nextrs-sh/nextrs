// mongodb 7.9 scenarios: a direct connection (directConnection=true) to a
// standalone server with SCRAM authentication. Multi-document transactions
// need a replica set and are not part of this fixture.
import { MongoClient, type MongoClientOptions } from "mongodb";
import { cfg, type Ctx, failure, type Scenario, serr, sleep, warm, waitFor, withAddr, withPassword } from "./harness";

const client = (ctx: Ctx, opts: MongoClientOptions = {}, url = cfg.mongoUrl) =>
  new MongoClient(url, { appName: ctx.app, serverSelectionTimeoutMS: 30_000, connectTimeoutMS: 30_000, maxPoolSize: 1, ...opts });

const use = async <T>(ctx: Ctx, opts: MongoClientOptions, fn: (c: MongoClient) => Promise<T>, url?: string) => {
  const c = client(ctx, opts, url);
  try {
    return await fn(c);
  } finally {
    await c.close();
  }
};
const items = (c: MongoClient) => c.db("ecodb").collection<{ key: string; n: number; tag?: string }>("items");
const noId = <T extends { _id?: unknown }>(docs: T[]) => docs.map(({ _id, ...rest }) => rest);
// A server-side wait, for overlapping and long-running operations: a find
// on `ecodb.sleep`, which holds exactly one document (the runner inserts
// it), so the $where function runs once.
const slow = (c: MongoClient, ms: number, comment?: string) =>
  c.db("ecodb").collection("sleep").find({ $where: `sleep(${ms}) || true` }, comment ? { comment } : {}).toArray();

export const scenarios: Record<string, Scenario> = {
  cold: (ctx) =>
    use(ctx, {}, async (c) => {
      await c.connect();
      const ping = await c.db("admin").command({ ping: 1 });
      const hello = await c.db("admin").command({ hello: 1 });
      const status = await c.db("admin").command({ connectionStatus: 1 });
      return { ping: ping.ok, isWritablePrimary: hello.isWritablePrimary, authenticatedUsers: status.authInfo.authenticatedUsers };
    }),

  warm: (ctx) =>
    warm(ctx, "mongodb.warm", () => client(ctx, { maxPoolSize: 2 }), async (c) => {
      const r = await c.db("admin").command({ ping: 1 });
      return [{ ping: r.ok, n: await items(c).countDocuments({ key: "warm-none" }) }];
    }),

  crud: (ctx) =>
    use(ctx, {}, async (c) => {
      const col = items(c);
      await col.deleteMany({ key: ctx.key });
      const one = await col.insertOne({ key: ctx.key, n: 1 });
      const many = await col.insertMany([{ key: ctx.key, n: 2 }, { key: ctx.key, n: 3, tag: "x" }]);
      const found = noId(await col.find({ key: ctx.key }).sort({ n: 1 }).toArray());
      const updated = await col.updateOne({ key: ctx.key, n: 2 }, { $set: { tag: "y" } });
      const upserted = await col.updateOne({ key: ctx.key, n: 9 }, { $set: { tag: "u" } }, { upsert: true });
      const fau = await col.findOneAndUpdate({ key: ctx.key, n: 1 }, { $inc: { n: 10 } }, { returnDocument: "after", projection: { _id: 0 } });
      const deleted = await col.deleteOne({ key: ctx.key, n: 3 });
      const agg = await col.aggregate([{ $match: { key: ctx.key } }, { $group: { _id: null, sum: { $sum: "$n" }, count: { $sum: 1 } } }, { $project: { _id: 0 } }]).toArray();
      const count = await col.countDocuments({ key: ctx.key });
      const final = noId(await col.find({ key: ctx.key }).sort({ n: 1 }).toArray());
      await col.deleteMany({ key: ctx.key });
      return {
        insertedOne: one.acknowledged, insertedMany: many.insertedCount, found,
        updated: { matched: updated.matchedCount, modified: updated.modifiedCount },
        upserted: { matched: upserted.matchedCount, upsertedCount: upserted.upsertedCount },
        findOneAndUpdate: fau, deleted: deleted.deletedCount, agg, count, final,
      };
    }),

  concurrent: (ctx) =>
    use(ctx, { maxPoolSize: 4 }, async (c) => {
      const all = await Promise.all(Array.from({ length: 16 }, (_, i) => c.db("ecodb").aggregate([{ $documents: [{ v: i * 2 }] }]).toArray()));
      return { values: all.map((r) => r[0].v) };
    }),

  // maxPoolSize 3, nine overlapping operations: the driver opens at most
  // three pool connections (CMAP events; the monitoring connections are
  // not part of the pool).
  pool: (ctx) => {
    const created: number[] = [];
    let maxCheckedOut = 0;
    let out = 0;
    return use(ctx, { maxPoolSize: 3, monitorCommands: false }, async (c) => {
      c.on("connectionCreated", (e) => created.push(e.connectionId as number));
      c.on("connectionCheckedOut", () => { out++; maxCheckedOut = Math.max(maxCheckedOut, out); });
      c.on("connectionCheckedIn", () => { out--; });
      await c.connect();
      const all = await Promise.all(Array.from({ length: 9 }, () => slow(c, 150)));
      return { queries: all.length, connectionsCreated: created.length, maxCheckedOut };
    });
  },

  "constraint-error": (ctx) =>
    use(ctx, {}, async (c) => {
      const col = items(c);
      await col.deleteMany({ key: ctx.key });
      await col.insertOne({ key: ctx.key, n: 1 });
      const error = await failure(() => col.insertOne({ key: ctx.key, n: 1 }));
      const bulk = await failure(() => col.insertMany([{ key: ctx.key, n: 2 }, { key: ctx.key, n: 1 }, { key: ctx.key, n: 3 }], { ordered: true }));
      const rowsAfter = await col.countDocuments({ key: ctx.key });
      await col.deleteMany({ key: ctx.key });
      if (error.meta) delete error.meta;
      return { error, bulk: { name: bulk.name, code: bulk.code }, rowsAfter };
    }),

  // killOp on an operation in flight (found by its comment), then the same
  // client again. The server cannot close one chosen connection, so this is
  // the server-side termination MongoDB offers.
  "server-terminate": (ctx) =>
    use(ctx, {}, async (c) => {
      await c.connect();
      const comment = `ecodb-kill-${ctx.key}`;
      const running = slow(c, 10_000, comment).then(() => null, serr);
      const admin = client({ ...ctx, app: `${ctx.app}.admin` });
      try {
        let opid: unknown;
        await waitFor(async () => {
          const ops = await admin.db("admin").aggregate([{ $currentOp: { allUsers: true } }, { $match: { "command.comment": comment } }]).toArray();
          opid = ops[0]?.opid;
          return opid !== undefined;
        });
        await admin.db("admin").command({ killOp: 1, op: opid });
      } finally {
        await admin.close();
      }
      const inflightError = await running;
      const after = await c.db("admin").command({ ping: 1 });
      return { inflightError, recovered: after.ok === 1 };
    }),

  "connect-timeout": (ctx) =>
    use(ctx, { serverSelectionTimeoutMS: 2000, connectTimeoutMS: 1000 }, async (c) => ({ error: await failure(() => c.connect()) }), withAddr(cfg.mongoUrl, cfg.hang)),
  refused: (ctx) =>
    use(ctx, { serverSelectionTimeoutMS: 1500 }, async (c) => ({ error: await failure(() => c.connect()) }), withAddr(cfg.mongoUrl, cfg.closed)),
  "auth-failure": (ctx) =>
    use(ctx, {}, async (c) => ({ error: await failure(() => c.connect()) }), withPassword(cfg.mongoUrl, "wrong-password")),

  // One pool connection held by a slow operation: the next operation waits
  // for waitQueueTimeoutMS and fails; afterwards the pool works.
  "pool-exhaustion": (ctx) =>
    use(ctx, { maxPoolSize: 1, waitQueueTimeoutMS: 300 }, async (c) => {
      await c.connect();
      const holder = slow(c, 1500);
      await sleep(200);
      const error = await failure(() => items(c).countDocuments({ key: ctx.key }));
      await holder;
      const after = await items(c).countDocuments({ key: ctx.key });
      return { error, usableAfter: after === 0 };
    }),
};
