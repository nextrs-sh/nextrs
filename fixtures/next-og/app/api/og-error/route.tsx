import { ImageResponse } from "next/og";

export const dynamic = "force-dynamic";

// satori refuses a <div> with several children and no display: flex; the
// route awaits the body and reports the error.
export async function GET() {
  try {
    const response = new ImageResponse(
      (
        <div>
          <span>a</span>
          <span>b</span>
        </div>
      ),
      { width: 200, height: 100 },
    );
    await response.arrayBuffer();
    return Response.json({ rendered: true });
  } catch (error) {
    const e = error as Error;
    return Response.json({ rendered: false, name: e.name, message: String(e.message).slice(0, 160) }, { status: 500 });
  }
}
