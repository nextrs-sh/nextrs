// A route group nested inside an intercepting segment.
export default function FramedLayout({ children }: { children: React.ReactNode }) {
  return <div id="sketch-frame">{children}</div>;
}
