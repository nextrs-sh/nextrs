export const dynamic = "force-dynamic";

export function GET(request: Request) {
  return Response.json({ router: "app", url: new URL(request.url).pathname, user: request.headers.get("x-user") });
}
