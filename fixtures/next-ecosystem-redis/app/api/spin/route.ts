import { connection } from "next/server";

// Blocks its isolate for ?ms= (NextRS's --js-stall-timeout then replaces
// the isolate, which must load the cache handlers again).
export async function GET(request: Request) {
  await connection();
  const ms = Number(new URL(request.url).searchParams.get("ms") ?? 0);
  const end = Date.now() + ms;
  while (Date.now() < end) {}
  return new Response("spun");
}
