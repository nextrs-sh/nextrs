import { ImageResponse } from "next/og";

export const dynamic = "force-dynamic";

// ImageResponse's status and statusText options, and a header it does not
// set itself.
export async function GET() {
  return new ImageResponse(<div style={{ fontSize: 40, display: "flex" }}>Created</div>, {
    width: 400,
    height: 200,
    status: 201,
    statusText: "Created",
    headers: { "Content-Disposition": 'inline; filename="card.png"' },
  });
}
