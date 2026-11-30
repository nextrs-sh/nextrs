import { Show } from "../../../lib/show";

// An App Router dynamic route under a segment named like a locale.
export default async function DeSlug({ params }: { params: Promise<{ slug: string }> }) {
  const { slug } = await params;
  return <Show kind="app-de-slug" value={slug} />;
}
