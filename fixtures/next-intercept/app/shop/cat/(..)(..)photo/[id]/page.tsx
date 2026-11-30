import { title } from "../../../../lib/photos";

export default async function ShopPhoto({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return (
    <div id="shop-photo" data-intercepted="shop" data-id={id}>
      shop intercepted {title(id)}
    </div>
  );
}
