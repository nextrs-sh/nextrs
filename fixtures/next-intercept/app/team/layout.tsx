export default function TeamLayout({
  children,
  modal,
}: {
  children: React.ReactNode;
  modal: React.ReactNode;
}) {
  return (
    <div id="team-layout">
      {children}
      <div id="team-modal-slot">{modal}</div>
    </div>
  );
}
