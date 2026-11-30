export default function FeedLayout({
  children,
  panel,
}: {
  children: React.ReactNode;
  panel: React.ReactNode;
}) {
  return (
    <div id="feed-layout">
      <div id="feed-children">{children}</div>
      <aside id="feed-panel">{panel}</aside>
    </div>
  );
}
