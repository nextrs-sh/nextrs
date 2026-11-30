import { Close } from "../../../lib/close";

export default async function DocsModal({ params }: { params: Promise<{ slug: string[] }> }) {
  const { slug } = await params;
  return (
    <dialog open id="docs-modal" data-slug={slug.join("/")}>
      <p>docs modal {slug.join(" / ")}</p>
      <Close />
    </dialog>
  );
}
