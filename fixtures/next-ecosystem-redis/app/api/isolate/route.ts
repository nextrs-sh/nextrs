import { connection } from "next/server";
import { isolateId } from "../../../lib/isolate";

export async function GET() {
  await connection();
  return Response.json({ isolate: isolateId() });
}
