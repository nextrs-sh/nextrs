import { connection } from "next/server";

// The handlers' call log (and ?clear=1 to empty it).
export async function GET(request: Request) {
  await connection();
  const log = ((globalThis as Record<symbol, unknown>)[Symbol.for("nextrs-fixture.cache-log")] ?? []) as unknown[];
  const copy = [...log];
  if (new URL(request.url).searchParams.get("clear")) log.length = 0;
  return Response.json(copy);
}
