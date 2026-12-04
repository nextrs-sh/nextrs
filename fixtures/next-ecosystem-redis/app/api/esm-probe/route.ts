import { connection } from "next/server";

type Probe = (kind: string, name: string) => Promise<unknown>;

// GET ?kind=import|read|resolve&name=<target>: asks the "use cache"
// handler's module graph (cache-handlers/probe/install.mjs) to import,
// read or resolve one of its named targets.
export async function GET(request: Request) {
  await connection();
  const params = new URL(request.url).searchParams;
  const probe = (globalThis as Record<symbol, Probe | undefined>)[Symbol.for("nextrs-fixture.esm-probe")];
  if (!probe) return Response.json({ ok: false, name: "NoProbe", message: "the handler module is not loaded" }, { status: 503 });
  return Response.json(await probe(params.get("kind") ?? "import", params.get("name") ?? ""));
}
