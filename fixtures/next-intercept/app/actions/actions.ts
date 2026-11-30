"use server";

import { cookies } from "next/headers";

export async function like(formData: FormData) {
  const id = String(formData.get("id") ?? "");
  (await cookies()).set("liked", id);
}
