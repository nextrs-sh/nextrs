export default async function Member({ params }: { params: Promise<{ member: string }> }) {
  const { member } = await params;
  return (
    <article id="member-page" data-id={member}>
      member page {member}
    </article>
  );
}
