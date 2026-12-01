// Interception routes with Cache Components (tests/compat/cache-intercept.mjs):
// /album/pic/[id] is a full page; a soft navigation from /album renders
// the intercepting @modal/(.)pic/[id] instead. Both show the same
// "use cache" entry, and the modal also a "use cache: private" value.
export default function AlbumLayout({ children, modal }: { children: React.ReactNode; modal: React.ReactNode }) {
  return (
    <section id="album">
      {children}
      {modal}
    </section>
  );
}
