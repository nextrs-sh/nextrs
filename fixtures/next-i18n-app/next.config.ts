import type { NextConfig } from "next";

// Next's legacy i18n config in an application with App Router and Pages
// Router routes. Next warns that i18n "is unsupported in App Router" and
// serves App Router routes only without a locale prefix or under the
// default locale; this fixture records what next start does with each
// kind of route. NEXTRS_VARIANT (also given to `next start`):
//   default   sub-path locales en (default), fr, de
//   domains   domain locales: example.com (en), example.fr (fr)
//   base-path-slash  sub-path locales under basePath "/base" with
//             trailingSlash (combination coverage)
//   single-locale  one locale, en (CVE-2026-64642: a proxy bypass in
//             App Router builds with a single locale)
const variant = process.env.NEXTRS_VARIANT ?? "default";

const nextConfig: NextConfig = {
  distDir: variant === "default" ? ".next" : `.next-${variant}`,
  basePath: variant === "base-path-slash" ? "/base" : undefined,
  trailingSlash: variant === "base-path-slash",
  i18n: {
    locales: variant === "single-locale" ? ["en"] : ["en", "fr", "de"],
    defaultLocale: "en",
    domains:
      variant === "domains"
        ? [
            { domain: "example.com", defaultLocale: "en" },
            { domain: "example.fr", defaultLocale: "fr", http: true },
          ]
        : undefined,
  },
  async headers() {
    return [{ source: "/about", headers: [{ key: "x-config-about", value: "1" }] }];
  },
  async redirects() {
    return [{ source: "/old-about", destination: "/about", permanent: false }];
  },
  async rewrites() {
    return {
      beforeFiles: [],
      afterFiles: [
        { source: "/rw-blog/:slug", destination: "/blog/:slug" },
        { source: "/rw-pages", destination: "/pages-ssr" },
      ],
      fallback: [],
    };
  },
};

export default nextConfig;
