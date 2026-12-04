import { iso } from "@/lib/harness";

export const dynamic = "force-dynamic";

// Keeps the CPU busy for ?ms= (default 15 s). On NextRS, past
// --js-stall-timeout, the isolate is terminated and replaced; the runner
// uses it to check what happens to that isolate's database connections.
export function GET(req: Request) {
  const ms = Number(new URL(req.url).searchParams.get("ms") ?? 15000);
  const id = iso();
  const until = Date.now() + ms;
  while (Date.now() < until) {}
  return Response.json({ spun: ms, iso: id });
}
