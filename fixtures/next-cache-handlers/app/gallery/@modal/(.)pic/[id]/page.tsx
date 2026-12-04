const BUILT = Date.now();

export function generateStaticParams() {
  return [{ id: "1" }];
}

export default async function PicModal({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return <dialog open id="pic-modal" data-id={id}>{`modal at=${BUILT}`}</dialog>;
}
