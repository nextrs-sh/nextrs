import { ImageResponse } from "next/og";

// A dynamic icon (rendered per request, not at build time).
export const size = { width: 32, height: 32 };
export const contentType = "image/png";
export const dynamic = "force-dynamic";

export default function Icon() {
  return new ImageResponse(
    (
      <div style={{ width: "100%", height: "100%", display: "flex", alignItems: "center", justifyContent: "center", background: "#111", color: "#fff", fontSize: 24, borderRadius: 6 }}>
        N
      </div>
    ),
    size,
  );
}
