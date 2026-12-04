"use server";

import { updateTag } from "next/cache";

// Expires the artworks' cached stamp: the prerendered page and its
// prerendered intercepting route both read it, so both must render again.
export async function refreshArt() {
  updateTag("art");
}
