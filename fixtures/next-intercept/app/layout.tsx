import { Nav } from "./lib/nav";

export default function RootLayout({
  children,
  modal,
}: {
  children: React.ReactNode;
  modal: React.ReactNode;
}) {
  return (
    <html lang="en">
      <body>
        <Nav />
        <main id="children">{children}</main>
        <div id="modal-slot">{modal}</div>
      </body>
    </html>
  );
}
