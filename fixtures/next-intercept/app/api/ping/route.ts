export const dynamic = "force-dynamic";

export async function GET(request: Request) {
  return Response.json({ ok: true, user: request.headers.get("x-feed-user") });
}
