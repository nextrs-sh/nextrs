"use server";

import { revalidatePath, revalidateTag, updateTag } from "next/cache";

export async function invalidate(formData: FormData) {
  const how = String(formData.get("how"));
  const target = String(formData.get("target") ?? "");
  if (how === "updateTag") updateTag(target);
  else if (how === "revalidateTag") revalidateTag(target, "max");
  else if (how === "revalidatePath") revalidatePath(target);
  else throw new Error(`unknown invalidation ${how}`);
}
