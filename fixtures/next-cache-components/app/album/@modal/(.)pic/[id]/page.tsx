import { Suspense } from "react";
import { getPic, getPrivate } from "../../../../data";

export function generateStaticParams() {
  return [{ id: "static" }];
}

async function PicModal({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const pic = await getPic(id);
  const mine = await getPrivate(`pic-${id}`);
  return (
    <div id="pic-modal" data-id={id}>
      <p id="pic-modal-data">{`pic=${pic.id} hit=${pic.hit} at=${pic.at}`}</p>
      <p id="pic-modal-user">{`user=${mine.user}`}</p>
    </div>
  );
}

export default function PicModalPage({ params }: { params: Promise<{ id: string }> }) {
  return (
    <Suspense fallback={<p>loading</p>}>
      <PicModal params={params} />
    </Suspense>
  );
}
