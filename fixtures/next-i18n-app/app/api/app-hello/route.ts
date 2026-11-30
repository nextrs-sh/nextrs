export const dynamic = "force-dynamic";

export function GET(request: Request) {
  return Response.json({ router: "app", api: true, url: new URL(request.url).pathname });
}
