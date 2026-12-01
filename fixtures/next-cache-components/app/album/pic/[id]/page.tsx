import { Suspense } from "react";
import { getPic } from "../../../data";

export function generateStaticParams() {
  return [{ id: "static" }];
}

async function Pic({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const pic = await getPic(id);
  return <p id="pic-page" data-id={id}>{`pic=${pic.id} hit=${pic.hit} at=${pic.at}`}</p>;
}

export default function PicPage({ params }: { params: Promise<{ id: string }> }) {
  return (
    <Suspense fallback={<p>loading</p>}>
      <Pic params={params} />
    </Suspense>
  );
}
