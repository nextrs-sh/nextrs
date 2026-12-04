import { ImageResponse } from "next/og";

export const dynamic = "force-dynamic";

// A small SVG as a data: URL (satori decodes it itself; no fetch).
const dot =
  "data:image/svg+xml;base64," +
  Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><circle cx="32" cy="32" r="28" fill="#e63946"/></svg>').toString("base64");

// A route handler image with its own headers, as Next's documentation
// shows them (ImageResponse options.headers).
export async function GET(_request: Request, { params }: { params: Promise<{ title: string }> }) {
  const { title } = await params;
  return new ImageResponse(
    (
      <div style={{ width: "100%", height: "100%", display: "flex", flexDirection: "column", alignItems: "center", justifyContent: "center", background: "linear-gradient(90deg, #ffffff, #d8d8e8)", fontSize: 72 }}>
        <img src={dot} width={64} height={64} alt="" />
        <div style={{ display: "flex", marginTop: 24, color: "#0b3d91" }}>{decodeURIComponent(title)}</div>
        <div style={{ display: "flex", fontSize: 28, color: "#555", border: "2px solid #555", borderRadius: 12, padding: "4px 16px", marginTop: 16 }}>
          next/og
        </div>
      </div>
    ),
    { width: 1200, height: 630, headers: { "Cache-Control": "public, max-age=60", "X-OG": "dynamic" } },
  );
}
