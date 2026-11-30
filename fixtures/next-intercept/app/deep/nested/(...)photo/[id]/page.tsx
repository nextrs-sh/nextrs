import { title } from "../../../../lib/photos";

export default async function DeepPhoto({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return (
    <div id="deep-photo" data-intercepted="deep" data-id={id}>
      deep intercepted {title(id)}
    </div>
  );
}
