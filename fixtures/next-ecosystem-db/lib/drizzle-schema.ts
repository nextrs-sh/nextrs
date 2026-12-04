import { integer, pgTable, primaryKey, text } from "drizzle-orm/pg-core";

export const items = pgTable("ecodb_items", { key: text("key").notNull(), n: integer("n").notNull() }, (t) => [
  primaryKey({ columns: [t.key, t.n] }),
]);
