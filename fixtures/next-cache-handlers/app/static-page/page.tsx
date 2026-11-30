import { cacheLife, cacheTag } from "next/cache";

// A fully static page: prerendered at build, then served from the cache
// until revalidatePath("/static-page") or revalidateTag("static-tag").
async function stamp() {
  "use cache";
  cacheLife("max");
  cacheTag("static-tag");
  return Date.now();
}

export default async function Page() {
  return <p id="value">{`static at=${await stamp()}`}</p>;
}
