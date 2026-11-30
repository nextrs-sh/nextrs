import { notFound } from "next/navigation";
import { PHOTOS, PRERENDERED, title } from "../../lib/photos";

export function generateStaticParams() {
  return PRERENDERED.map((id) => ({ id }));
}

export default async function PhotoPage({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  if (!PHOTOS.includes(id)) notFound();
  return (
    <article id="photo-page" data-id={id}>
      <h1>{title(id)}</h1>
      <p>full page</p>
    </article>
  );
}
