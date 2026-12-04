// A route group whose routes have a parallel @modal slot with intercepting
// routes (the group is not part of any URL).
export default function GalleryGroupLayout({ children }: { children: React.ReactNode }) {
  return <section id="gallery-group">{children}</section>;
}
