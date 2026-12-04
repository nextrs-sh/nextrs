const BUILT = Date.now();

export function generateStaticParams() {
  return [{ id: "1" }];
}

export default async function PicPage({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return <article id="pic-page" data-id={id}>{`page at=${BUILT}`}</article>;
}
