export default async function SketchPage({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return <article id="sketch-page" data-id={id}>sketch {id}</article>;
}
