import Link from "next/link";
import { headers } from "next/headers";
import { PHOTOS } from "../lib/photos";

// Dynamic: reads request headers.
export default async function Feed() {
  const h = await headers();
  return (
    <section id="feed" data-ua={h.get("x-feed-user") ?? ""} data-nexturl={h.get("next-url") ?? "none"}>
      <h1>Feed</h1>
      {PHOTOS.map((id) => (
        <div key={id}>
          <Link href={`/photo/${id}`} id={`feed-photo-${id}`}>feed photo {id}</Link>{" "}
          <Link href={`/feed/item/${id}`} id={`feed-item-${id}`}>item {id}</Link>
        </div>
      ))}
    </section>
  );
}
