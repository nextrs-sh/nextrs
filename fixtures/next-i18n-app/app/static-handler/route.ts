export function GET() {
  return Response.json({ router: "app", kind: "static-handler" });
}
