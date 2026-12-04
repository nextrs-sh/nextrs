import type { Metadata } from "next";

// A fixed metadataBase: the metadata image URLs are then the same on every
// server (tests/compat/og.mjs fetches their paths from each one).
export const metadata: Metadata = {
  metadataBase: new URL("https://og.example.com"),
  title: "nextrs next/og fixture",
};

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
