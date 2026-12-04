import { Close } from "../../../../../lib/close";
import { artStamp, ART_PRERENDERED } from "../../../../../lib/art";
import { refreshArt } from "../../../art-actions";

export function generateStaticParams() {
  return ART_PRERENDERED.map((id) => ({ id }));
}

export default async function ArtModal({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const stamp = await artStamp(id);
  return (
    <dialog open id="art-modal" data-id={id} data-stamp={stamp}>
      <form action={refreshArt} id="art-modal-refresh-form">
        <button type="submit" id="art-modal-refresh">refresh</button>
      </form>
      <Close />
    </dialog>
  );
}
