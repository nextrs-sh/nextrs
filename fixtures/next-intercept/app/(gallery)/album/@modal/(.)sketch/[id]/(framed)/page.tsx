import { Close } from "../../../../../../lib/close";

export default async function SketchModal({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return (
    <dialog open id="sketch-modal" data-id={id}>
      <p>sketch modal {id}</p>
      <Close />
    </dialog>
  );
}
