import { renderData } from "../../lib/isr";

// An optional catch-all under ISR: its root (/isr-all, no segments) and one
// nested path are prerendered; any other path is rendered on its first
// request and then cached. The cache-poisoning scenario (isr.mjs) asks for
// it in crafted forms, the route template spelled out included.
export const revalidate = 3600;

export function generateStaticParams() {
  return [{ slug: [] }, { slug: ["one", "two"] }];
}

export default async function All({ params }: { params: Promise<{ slug?: string[] }> }) {
  const { slug } = await params;
  const key = slug?.join("/") ?? "";
  const data = await renderData(`isr-all-${key || "root"}`, [`isr-all-${key || "root"}`]);
  return (
    <main>
      <h1 id="title">{`all ${key || "(root)"}`}</h1>
      <p id="stamp">{`stamp-${Date.now()}`}</p>
      <p id="hit">{String(data.hit)}</p>
    </main>
  );
}
