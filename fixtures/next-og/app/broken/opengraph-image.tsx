import { ImageResponse } from "next/og";

export const size = { width: 600, height: 300 };
export const contentType = "image/png";
export const dynamic = "force-dynamic";

// A metadata image whose function throws before rendering.
export default function Image(): ImageResponse {
  throw new Error("the image could not be made");
}
