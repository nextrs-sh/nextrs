import { iso } from "@/lib/harness";

export const dynamic = "force-dynamic";

// The isolate (NextRS) or process (next start) that answered.
export function GET() {
  return Response.json({ ok: true, iso: iso() });
}
