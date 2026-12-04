import { ImageResponse } from "next/og";

// Static: rendered once by next build and served from the build output.
export const size = { width: 600, height: 300 };
export const contentType = "image/png";
export const alt = "Static Open Graph image";

export default function Image() {
  return new ImageResponse(<div style={{ fontSize: 48, display: "flex" }}>Static OG</div>, size);
}
