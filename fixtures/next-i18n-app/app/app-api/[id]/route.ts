// An App Router route handler with a param: what it was given.
export async function GET(request: Request, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return Response.json({ router: "app", id, url: new URL(request.url).pathname });
}
