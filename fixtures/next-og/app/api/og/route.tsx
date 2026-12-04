import { ImageResponse } from "next/og";

export const dynamic = "force-dynamic";

export async function GET() {
  return new ImageResponse(<div style={{ fontSize: 64, display: "flex" }}>Hello OG</div>, { width: 600, height: 300 });
}
