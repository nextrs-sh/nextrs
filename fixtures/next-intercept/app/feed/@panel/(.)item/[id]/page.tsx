export default async function PanelItem({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return (
    <div id="panel-item" data-id={id}>
      panel item {id}
    </div>
  );
}
