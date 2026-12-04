import { ImageResponse } from "next/og";

export const size = { width: 1200, height: 600 };
export const contentType = "image/png";
export const alt = "Dynamic Twitter image";
export const dynamic = "force-dynamic";

export default async function Image({ params }: { params: Promise<{ slug: string }> }) {
  const { slug } = await params;
  return new ImageResponse(
    (
      <div style={{ width: "100%", height: "100%", display: "flex", flexDirection: "column", alignItems: "flex-start", justifyContent: "flex-end", padding: 64, background: "#1d3557", color: "#f1faee", fontSize: 64 }}>
        <div style={{ display: "flex" }}>Twitter card</div>
        <div style={{ display: "flex", fontSize: 40, opacity: 0.8 }}>{slug}</div>
      </div>
    ),
    size,
  );
}
