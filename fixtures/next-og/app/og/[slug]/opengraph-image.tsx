import { ImageResponse } from "next/og";

export const size = { width: 800, height: 400 };
export const contentType = "image/png";
export const alt = "Dynamic Open Graph image";
export const dynamic = "force-dynamic";

export default async function Image({ params }: { params: Promise<{ slug: string }> }) {
  const { slug } = await params;
  return new ImageResponse(
    (
      <div style={{ width: "100%", height: "100%", display: "flex", alignItems: "center", justifyContent: "center", background: "#f4f1de", fontSize: 48 }}>
        Post {slug}
      </div>
    ),
    size,
  );
}
