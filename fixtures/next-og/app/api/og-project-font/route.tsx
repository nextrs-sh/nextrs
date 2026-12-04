import { ImageResponse } from "next/og";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

export const dynamic = "force-dynamic";

// Next's documented pattern: a font from the project's own files
// (assets/ is filled before the build by scripts/compat-suite.sh). NextRS
// refuses this read by default: the file is outside its read roots. The
// error is reported as JSON so the suite can tell a refusal from a missing
// file.
export async function GET() {
  let font: Buffer;
  try {
    font = await readFile(join(process.cwd(), "assets/Geist-Regular.ttf"));
  } catch (error) {
    const e = error as NodeJS.ErrnoException;
    return Response.json({ rendered: false, code: e.code ?? null, message: String(e.message).slice(0, 200) }, { status: 500 });
  }
  return new ImageResponse(<div style={{ fontSize: 64, display: "flex", fontFamily: "ProjectFont" }}>Project font</div>, {
    width: 600,
    height: 300,
    fonts: [{ name: "ProjectFont", data: font, style: "normal", weight: 400 }],
  });
}
