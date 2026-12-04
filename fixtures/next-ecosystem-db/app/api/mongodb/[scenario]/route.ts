import { runScenario } from "@/lib/harness";
import { scenarios } from "@/lib/mongodb";

export const dynamic = "force-dynamic";

export async function GET(req: Request, { params }: { params: Promise<{ scenario: string }> }) {
  return runScenario("mongodb", scenarios, req, (await params).scenario);
}
