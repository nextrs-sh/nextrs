import { revalidatePath, revalidateTag } from "next/cache";
import { connection } from "next/server";

export async function POST(request: Request) {
  await connection();
  const { tag, path } = (await request.json()) as { tag?: string; path?: string };
  if (tag) revalidateTag(tag, "max");
  if (path) revalidatePath(path);
  return Response.json({ tag: tag ?? null, path: path ?? null });
}
