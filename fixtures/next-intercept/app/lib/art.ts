import { unstable_cache } from "next/cache";

// A stamp cached under the "art" tag, shared by /album/art/[id] and the
// route intercepting it: a Server Action that expires the tag changes both.
export const artStamp = unstable_cache(
  async (id: string) => `${id}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
  ["art-stamp"],
  { tags: ["art"] },
);

// Artwork 1 is prerendered (generateStaticParams); 2 renders on demand.
export const ART_PRERENDERED = ["1"];
