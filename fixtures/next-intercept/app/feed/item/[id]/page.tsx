export default async function Item({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return (
    <article id="item-page" data-id={id}>
      item page {id}
    </article>
  );
}
