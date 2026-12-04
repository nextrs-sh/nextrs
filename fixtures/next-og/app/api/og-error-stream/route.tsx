import { ImageResponse } from "next/og";

export const dynamic = "force-dynamic";

// The same refusal, returned unawaited: ImageResponse renders while its
// body streams, after the status line.
export async function GET() {
  return new ImageResponse(
    (
      <div>
        <span>a</span>
        <span>b</span>
      </div>
    ),
    { width: 200, height: 100 },
  );
}
