// An interception route in a build with custom cache handlers: the
// intercepting route is prerendered and cached under its own key.
export default function GalleryLayout({
  children,
  modal,
}: {
  children: React.ReactNode;
  modal: React.ReactNode;
}) {
  return (
    <div id="gallery-layout">
      {children}
      <div id="gallery-modal-slot">{modal}</div>
    </div>
  );
}
