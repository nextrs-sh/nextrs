import { runScenario } from "@/lib/harness";
import { scenarios } from "@/lib/mysql2";

export const dynamic = "force-dynamic";

export async function GET(req: Request, { params }: { params: Promise<{ scenario: string }> }) {
  return runScenario("mysql2", scenarios, req, (await params).scenario);
}
