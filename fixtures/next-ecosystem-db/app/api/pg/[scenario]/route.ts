import { runScenario } from "@/lib/harness";
import { scenarios } from "@/lib/pg";

export const dynamic = "force-dynamic";

export async function GET(req: Request, { params }: { params: Promise<{ scenario: string }> }) {
  return runScenario("pg", scenarios, req, (await params).scenario);
}
