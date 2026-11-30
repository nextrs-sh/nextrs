import type { NextConfig } from "next";

// Interception routes: (.), (..), (..)(..) and (...) segments, parallel
// slots with default pages, dynamic and catch-all params, a marker on a
// dynamic segment, nested layouts.
//
// NEXTRS_VARIANT=base-path builds with basePath "/base" into
// .next-base-path; `next start` must run with the same NEXTRS_VARIANT.
const variant = process.env.NEXTRS_VARIANT ?? "default";

const nextConfig: NextConfig = {
  distDir: variant === "default" ? ".next" : `.next-${variant}`,
  basePath: variant === "base-path" ? "/base" : undefined,
};

export default nextConfig;
