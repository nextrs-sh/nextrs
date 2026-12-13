import { Show } from "../../../lib/show";

export const dynamic = "force-dynamic";

export default async function SecretAppItem({ params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  return <Show kind="secret-app-item" value={`top-secret|${id}`} />;
}
