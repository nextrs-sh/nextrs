import { runScenario } from "@/lib/harness";
import { scenarios } from "@/lib/postgres-js";

export const dynamic = "force-dynamic";

export async function GET(req: Request, { params }: { params: Promise<{ scenario: string }> }) {
  return runScenario("postgres", scenarios, req, (await params).scenario);
}
