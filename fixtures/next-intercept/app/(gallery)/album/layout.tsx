export default function AlbumLayout({
  children,
  modal,
}: {
  children: React.ReactNode;
  modal: React.ReactNode;
}) {
  return (
    <div id="album-layout">
      {children}
      <div id="album-modal-slot">{modal}</div>
    </div>
  );
}
