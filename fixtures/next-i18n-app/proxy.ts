import { NextResponse, type NextRequest } from "next/server";

// Reports the locale and path the proxy saw, and protects /secret-* paths
// of both routers (a missing session cookie redirects to /about).
export function proxy(request: NextRequest) {
  const { pathname, locale } = request.nextUrl;
  if (pathname.startsWith("/secret") && !request.cookies.get("session")) {
    const url = request.nextUrl.clone();
    url.pathname = "/about";
    return NextResponse.redirect(url);
  }
  const response = NextResponse.next();
  response.headers.set("x-proxy-locale", locale ?? "");
  response.headers.set("x-proxy-path", pathname);
  return response;
}

export const config = {
  matcher: ["/((?!_next/static|_next/image|favicon.ico).*)"],
};
