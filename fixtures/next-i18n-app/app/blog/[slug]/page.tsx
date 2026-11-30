import { headers } from "next/headers";
import { Show } from "../../../lib/show";

export default async function Blog({ params }: { params: Promise<{ slug: string }> }) {
  const { slug } = await params;
  const h = await headers();
  return <Show kind="app-blog" value={`${slug}|${h.get("x-user") ?? ""}`} />;
}
