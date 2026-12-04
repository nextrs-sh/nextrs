import { connection } from "next/server";
import { runStep } from "../../../../../lib/redis-steps";

// One Redis client operation (lib/redis-steps.ts).
export async function GET(_request: Request, { params }: { params: Promise<{ lib: string; step: string }> }) {
  await connection();
  const { lib, step } = await params;
  return Response.json(await runStep(lib, step));
}
