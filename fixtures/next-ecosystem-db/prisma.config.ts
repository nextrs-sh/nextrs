import { defineConfig } from "prisma/config";

// `prisma generate` needs no database: the connection is the driver
// adapter's, configured at run time (lib/prisma-common.ts).
export default defineConfig({ schema: "prisma/schema.prisma" });
