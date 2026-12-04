import { revalidatePath, revalidateTag } from "next/cache";
import { connection } from "next/server";

// POST {"tag"?, "path"?, "profile"?}: revalidateTag(tag, profile ?? "max")
// and/or revalidatePath(path).
export async function POST(request: Request) {
  await connection();
  const { tag, path, profile } = (await request.json()) as { tag?: string; path?: string; profile?: string };
  if (tag) revalidateTag(tag, profile ?? "max");
  if (path) revalidatePath(path);
  return Response.json({ tag: tag ?? null, path: path ?? null });
}
