import { runScenario } from "@/lib/harness";
import { scenarios } from "@/lib/drizzle-postgres";

export const dynamic = "force-dynamic";

export async function GET(req: Request, { params }: { params: Promise<{ scenario: string }> }) {
  return runScenario("drizzle-postgres", scenarios, req, (await params).scenario);
}
