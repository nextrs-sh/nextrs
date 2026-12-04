import { ImageResponse } from "next/og";

// Several images from one file (generateImageMetadata), each with its size.
export const contentType = "image/png";
export const dynamic = "force-dynamic";

const images = {
  small: { width: 400, height: 210 },
  large: { width: 1200, height: 630 },
} as const;

export function generateImageMetadata() {
  return Object.entries(images).map(([id, size]) => ({ id, size, alt: `Gallery ${id}`, contentType }));
}

export default async function Image({ id }: { id: Promise<string | number> | string | number }) {
  const key = String(await id) as keyof typeof images;
  const size = images[key];
  return new ImageResponse(
    (
      <div style={{ width: "100%", height: "100%", display: "flex", alignItems: "center", justifyContent: "center", background: "#2a9d8f", color: "#fff", fontSize: size.height / 5 }}>
        Gallery {key}
      </div>
    ),
    size,
  );
}
