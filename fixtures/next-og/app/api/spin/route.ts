import { connection } from "next/server";

// Blocks its isolate for ?ms= (scripts/compat-suite.sh: NextRS's
// --js-stall-timeout then terminates and replaces the isolate, which must
// load @vercel/og and its WebAssembly again).
export async function GET(request: Request) {
  await connection();
  const ms = Number(new URL(request.url).searchParams.get("ms") ?? 0);
  const end = Date.now() + ms;
  while (Date.now() < end) {}
  return new Response("spun");
}
