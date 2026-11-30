import { Close } from "../../../lib/close";
import { PRERENDERED, title } from "../../../lib/photos";

export function generateStaticParams() {
  return PRERENDERED.map((id) => ({ id }));
}

export default async function PhotoModal({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return (
    <dialog open id="photo-modal" data-intercepted="root" data-id={id}>
      <p>modal {title(id)}</p>
      <Close />
    </dialog>
  );
}
