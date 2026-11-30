// An interception marker on a dynamic segment: the routes-manifest
// destination is `/team/(.):nxtImember`.
export default async function MemberModal({ params }: { params: Promise<{ member: string }> }) {
  const { member } = await params;
  return (
    <dialog open id="member-modal" data-id={member}>
      member modal {member}
    </dialog>
  );
}
