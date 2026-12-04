import { ImageResponse } from "next/og";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

export const dynamic = "force-dynamic";

// A font read from an installed package (node_modules is readable under
// NextRS's default read policy).
export async function GET() {
  const font = await readFile(join(process.cwd(), "node_modules/next/dist/compiled/@vercel/og/Geist-Regular.ttf"));
  return new ImageResponse(<div style={{ fontSize: 64, display: "flex", fontFamily: "PackageFont" }}>Font from a package</div>, {
    width: 600,
    height: 300,
    fonts: [{ name: "PackageFont", data: font, style: "normal", weight: 400 }],
  });
}
