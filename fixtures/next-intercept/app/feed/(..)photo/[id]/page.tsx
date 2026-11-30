import { headers } from "next/headers";
import { title } from "../../../lib/photos";

// Rendered on demand: reads a request header.
export default async function FeedPhoto({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const h = await headers();
  return (
    <div id="feed-photo" data-intercepted="feed" data-id={id} data-user={h.get("x-feed-user") ?? ""} data-nexturl={h.get("next-url") ?? "none"}>
      feed intercepted {title(id)}
    </div>
  );
}
