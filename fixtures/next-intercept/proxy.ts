import { NextResponse, type NextRequest } from "next/server";

// Proxy rewrites onto interception routes (tests/compat/intercept.mjs,
// "proxy-*"): /via-proxy/<path> is rewritten to /<path>, and the response
// reports the Next-URL header the proxy saw; /via-proxy/to-photo redirects.
// The matcher keeps every other path off the proxy.
export function proxy(request: NextRequest) {
  const url = request.nextUrl.clone();
  const rest = url.pathname.replace(/^\/via-proxy/, "") || "/";
  if (rest === "/to-photo") {
    url.pathname = "/photo/1";
    return NextResponse.redirect(url);
  }
  url.pathname = rest;
  const response = NextResponse.rewrite(url);
  response.headers.set("x-proxy-next-url", request.headers.get("next-url") ?? "-");
  return response;
}

export const config = {
  matcher: ["/via-proxy/:path*"],
};
