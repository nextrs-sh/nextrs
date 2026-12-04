import { runScenario } from "@/lib/harness";
import { scenarios } from "@/lib/prisma-fetch";

export const dynamic = "force-dynamic";

export async function GET(req: Request, { params }: { params: Promise<{ scenario: string }> }) {
  return runScenario("prisma-fetch", scenarios, req, (await params).scenario);
}
