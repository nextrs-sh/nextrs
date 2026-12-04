import { artStamp, ART_PRERENDERED } from "../../../../lib/art";
import { refreshArt } from "../../art-actions";

export function generateStaticParams() {
  return ART_PRERENDERED.map((id) => ({ id }));
}

export default async function ArtPage({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const stamp = await artStamp(id);
  return (
    <article id="art-page" data-id={id} data-stamp={stamp}>
      <form action={refreshArt} id="art-refresh-form">
        <button type="submit" id="art-refresh">refresh</button>
      </form>
    </article>
  );
}
