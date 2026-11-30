export default async function Docs({ params }: { params: Promise<{ slug: string[] }> }) {
  const { slug } = await params;
  return (
    <article id="docs-page" data-slug={slug.join("/")}>
      <h1>docs {slug.join(" / ")}</h1>
    </article>
  );
}
