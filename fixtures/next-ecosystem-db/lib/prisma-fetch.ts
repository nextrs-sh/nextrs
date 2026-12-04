// Prisma 7 with a fetch-based driver adapter (lib/http-pg-adapter.ts).
import { PrismaClient } from "../generated/prisma/client";
import { cfg, type Ctx, failure, type Scenario, warm } from "./harness";
import { HttpPgAdapterFactory } from "./http-pg-adapter";
import { type Open, prismaScenarios } from "./prisma-common";

const open: Open = (_ctx: Ctx, opts = {}) => new PrismaClient({ adapter: new HttpPgAdapterFactory(opts.url ?? cfg.sqlHttp) });

const warmScenario = (ctx: Ctx) =>
  warm(ctx, "prisma-fetch.warm", () => open(ctx), async (prisma) => {
    const [row] = await prisma.$queryRaw<{ n: number }[]>`select 2 + ${2}::int as n`;
    const count = await prisma.item.count({ where: { key: "warm-none" } });
    return [{ n: row.n, count }];
  });

export const scenarios: Record<string, Scenario> = {
  ...prismaScenarios(open, warmScenario),

  // The SQL endpoint is not listening: fetch fails, Prisma reports it.
  async refused(ctx) {
    const prisma = open(ctx, { url: `http://${cfg.closed}` });
    try {
      return { error: await failure(() => prisma.item.count()) };
    } finally {
      await prisma.$disconnect();
    }
  },
};
